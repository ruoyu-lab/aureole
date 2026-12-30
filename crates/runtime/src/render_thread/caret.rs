//! 渲染线程这边的插入点交接。
//!
//! 主线程把插入点交给系统闪烁（[`CaretHandoff::Give`]）时，渲染线程先看做不做得了：macOS、8 位的表面、不透明的窗口、
//! 共用内存的设备、没有在动的合成层和着色器、没在改大小，插入点叠画在最后和画在显示列表里一样（不在离屏分组里、后面
//! 没有东西盖到它）。做得了：在一张离屏纹理上画一遍带插入点的这一帧，把插入点那一小块搬进系统的图层（`render::CaretLayer`），
//! 窗口里画没有插入点的这一帧，图层显示和这一帧的呈现在同一个系统事务里生效。做不了：退回主线程（它接着自己闪）。
//!
//! 收回（[`CaretHandoff::Take`]）：这一帧按节奏还亮着的话补画插入点（叠画在最后），图层藏起来和这一帧同时生效。
//! 交给系统以后渲染线程自己要画一帧时（主线程没发来新的一帧）也这样收回，再退回主线程，让它把插入点画回显示列表里。

use std::time::Duration;

use aureole_core::host::{CaretHandoff, SystemCaret};
use scene::{LayerTransform, Quad, ShaderFeatures, Viewport};

use super::RenderThread;
#[cfg(target_os = "macos")]
use super::DEVICE_GATE;

/// 这一帧要对插入点做的
pub(crate) enum CaretWork {
    /// 交给系统
    Give(SystemCaret),
    /// 收回：`Some` 时这一帧叠画它。`own`：渲染线程自己要画的一帧（主线程不知道），收回以后要退回主线程
    Take { lit: Option<(Quad, ShaderFeatures)>, own: bool },
}

/// 渲染线程上插入点交接的状态
#[derive(Default)]
pub(crate) struct CaretState {
    /// 这一轮收到的最后一次交接（同一轮里先交后收的，按收回算）
    received: Option<CaretHandoff>,
    /// 交给系统了的插入点（系统正在闪它）
    shown: Option<SystemCaret>,
    /// 窗口的 Metal 图层上面的系统图层（第一次交给系统时建）
    #[cfg(target_os = "macos")]
    layer: Option<render::CaretLayer>,
}

impl CaretState {
    /// 收到主线程一帧里的交接。同一轮里有几次时按最后一次：先交后收的按收回（没交出去，补画就行）；先收后交的按交出（窗口里的这一帧没有插入点，
    /// 系统换成新的一块接着闪）
    pub(crate) fn receive(&mut self, handoff: Option<CaretHandoff>) {
        if let Some(handoff) = handoff {
            self.received = Some(handoff);
        }
    }

    /// 交给系统了
    pub(crate) fn shown(&self) -> bool {
        self.shown.is_some()
    }

    /// 这一轮收到的交接，按 `time`（这一帧的宿主时刻）换成要做的事；`render_thread_frame`：这一帧是渲染线程自己要画的
    /// （没有主线程的帧），交给系统的要收回来
    pub(crate) fn take_work(&mut self, time: f64, render_thread_frame: bool) -> Option<CaretWork> {
        let lit = |c: &SystemCaret| render::caret_visible(c.epoch, c.period, time).then_some((c.quad, c.features));
        match self.received.take() {
            Some(CaretHandoff::Give(caret)) => Some(CaretWork::Give(caret)),
            Some(CaretHandoff::Take(caret)) => Some(CaretWork::Take { lit: caret.as_ref().and_then(lit), own: false }),
            Some(_) => None,
            None if render_thread_frame => self.shown.as_ref().map(|caret| CaretWork::Take { lit: lit(caret), own: true }),
            None => None,
        }
    }

    /// 交给系统成功了：系统在闪 `caret`
    pub(crate) fn given(&mut self, caret: SystemCaret) {
        self.shown = Some(caret);
    }

    /// 收回了（图层已经藏起来）
    pub(crate) fn taken(&mut self) {
        self.shown = None;
    }

    /// 系统的图层（还没有时挂上）
    #[cfg(target_os = "macos")]
    pub(crate) fn layer(&mut self, surface: &wgpu::Surface<'_>) -> Option<&mut render::CaretLayer> {
        if self.layer.is_none() {
            self.layer = render::CaretLayer::new(surface);
        }
        self.layer.as_mut()
    }

    /// 已经挂上的系统图层（收回时藏它用，没有时不建）
    #[cfg(target_os = "macos")]
    pub(crate) fn existing_layer(&mut self) -> Option<&mut render::CaretLayer> {
        self.layer.as_mut()
    }

    /// 不同步任何一帧，马上藏起图层（这一帧没画出来、在改大小）
    pub(crate) fn hide_now(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(layer) = self.layer.as_mut().filter(|l| l.shown()) {
            render::begin_transaction();
            layer.hide();
            render::commit_transaction();
        }
        self.shown = None;
    }
}

/// 插入点的交接这一帧呈现时要做的（`render` 里准备好）
pub(super) enum CaretStep {
    /// 显示画好的那一小块（在窗口里的范围，物理像素），系统按节奏闪它
    Show {
        caret: SystemCaret,
        #[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "只有 macOS 画得出那一小块，别的平台不会走到这一支"))]
        rect: [u32; 4],
    },
    /// 藏起来（这一帧已经叠画了插入点）。`own`：渲染线程自己收回的，之后退回主线程
    Hide { own: bool },
}

impl RenderThread {
    /// 准备这一帧对插入点做的：交给系统的画好那一小块（做不了时退回主线程，之前在闪的藏起来）；收回的这一帧叠画它
    pub(super) fn prepare_caret(&mut self, work: CaretWork, viewport: Viewport, layers: &[LayerTransform], time: Duration) -> Option<CaretStep> {
        match work {
            CaretWork::Take { lit, own } => {
                self.renderer.set_overlay(lit);
                Some(CaretStep::Hide { own })
            }
            CaretWork::Give(caret) => match self.caret_patch(&caret, viewport, layers, time) {
                Some(rect) => Some(CaretStep::Show { caret, rect }),
                None => {
                    self.return_caret();
                    self.caret.shown().then_some(CaretStep::Hide { own: false })
                }
            },
        }
    }

    /// 交给系统的插入点做得了时（见 `caret.rs`），在一张离屏纹理上画一遍带它的这一帧，把它那一小块搬进系统的图层的下一块，
    /// 等 GPU 写完；返回那一块在窗口里的范围（物理像素）
    #[cfg(target_os = "macos")]
    fn caret_patch(&mut self, caret: &SystemCaret, viewport: Viewport, layers: &[LayerTransform], time: Duration) -> Option<[u32; 4]> {
        let fits = !self.transparent
            && self.config.format == wgpu::TextureFormat::Bgra8UnormSrgb
            && self.renderer.writes_directly()
            && !self.occluded
            && !self.compositor.has_moving_layers()
            && !self.shaders_animating()
            // 模糊、滤镜刚停下、主线程还没重画：分组的样子和显示列表里的不一样，按列表判断不准
            && self.compositor.group_changes().is_empty()
            && self.caret_list.as_ref().is_some_and(|list| render::caret_overlay_fits(list, caret.index, &caret.quad, layers));
        if !fits {
            return None;
        }
        let size = [viewport.width, viewport.height];
        let rect = render::caret_patch_rect(&caret.quad, layers, self.scale, size)?;
        let format = self.config.format;
        let frame = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("caret frame"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            // 和窗口的表面一样不能拷贝：有背景模糊、混合模式时根走同一条路
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[format.remove_srgb_suffix()],
        });
        let surface = self.surface.as_ref()?;
        let patch = self.caret.layer(surface)?.patch(&self.gpu.device, [rect[2], rect[3]])?;
        let done = {
            let _submitting = DEVICE_GATE.read().unwrap_or_else(|e| e.into_inner());
            self.renderer.set_overlay(Some((caret.quad, caret.features)));
            self.renderer.render(&self.gpu, &frame, viewport, layers, time, self.background, None);
            self.renderer.copy_region(&self.gpu, &frame, [rect[0], rect[1]], &patch, [rect[2], rect[3]])
        };
        // 系统显示它之前要写完（提交已完成，等待期间释放 DEVICE_GATE，避免阻塞其他窗口配置表面）
        let _ = self.gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(done), timeout: Some(Duration::from_secs(1)) });
        Some(rect)
    }

    #[cfg(not(target_os = "macos"))]
    fn caret_patch(&mut self, _: &SystemCaret, _: Viewport, _: &[LayerTransform], _: Duration) -> Option<[u32; 4]> {
        None
    }

    /// 呈现这一帧，插入点的图层同时显示、藏起来（同一个系统事务）
    pub(super) fn present_with_caret(&mut self, texture: wgpu::SurfaceTexture, step: CaretStep) {
        #[cfg(target_os = "macos")]
        {
            render::begin_transaction();
            match &step {
                CaretStep::Show { caret, rect } => {
                    if let Some(surface) = self.surface.as_ref()
                        && let Some(layer) = self.caret.layer(surface)
                    {
                        layer.show(*rect, self.scale, caret.epoch, caret.period);
                    }
                }
                CaretStep::Hide { .. } => {
                    if let Some(layer) = self.caret.existing_layer() {
                        layer.hide();
                    }
                }
            }
            super::present(&self.gpu.queue, texture);
            render::commit_transaction();
        }
        #[cfg(not(target_os = "macos"))]
        super::present(&self.gpu.queue, texture);
        match step {
            CaretStep::Show { caret, .. } => self.caret.given(caret),
            CaretStep::Hide { own } => {
                self.caret.taken();
                if own {
                    self.return_caret();
                }
            }
        }
    }

    /// 准备好了交接、这一帧却没画出来（表面给不出纹理）：交出的退回主线程，收回的马上藏起来（渲染线程自己收回的也退回）
    pub(super) fn abandon_caret(&mut self, step: Option<CaretStep>) {
        match step {
            Some(CaretStep::Show { .. }) => self.return_caret(),
            Some(CaretStep::Hide { own }) => {
                // 这一帧要叠画的插入点还记在渲染器里：不去掉的话下一帧在旧的位置多画一个
                self.renderer.set_overlay(None);
                self.caret.hide_now();
                if own {
                    self.return_caret();
                }
            }
            None => {}
        }
    }

    /// 这一轮没画出来（不画、表面给不出纹理、在改大小）时没做的交接：交出的退回主线程，收回的马上藏起来
    pub(super) fn settle_caret(&mut self, own: bool) {
        match self.caret_work.take() {
            Some(CaretWork::Give(_)) => {
                self.return_caret();
                self.caret.hide_now();
            }
            Some(CaretWork::Take { own: taken_by_self, .. }) => {
                self.caret.hide_now();
                if taken_by_self || own {
                    self.return_caret();
                }
            }
            None => {}
        }
    }

    /// 交给系统闪烁的插入点退回主线程（它下一帧接着自己闪），叫醒它
    fn return_caret(&self) {
        self.handback.return_caret();
        self.main.send(|| {});
    }
}
