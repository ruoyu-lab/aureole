//! 零拷贝 2D 界面 GPU 纹理目标（[`UiTextureTarget`]）：
//! 主线程将任意 Aureole 2D 视图产出的 `DisplayList` / 合成层 / 图集更新提交进来，
//! 渲染线程在同一块 [`Gpu`] 上按需离屏绘制为 `Rgba8UnormSrgb` GPU 纹理并跨帧缓存，
//! 零 CPU 像素回读，可直接作为材质贴图绑定到 3D 表面或自定义着色器。

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::{AtlasUpdate, Color, DisplayList, Gpu, LayerTransform, Offscreen, Viewport};

struct UiTextureInner {
    viewport: Viewport,
    clear: Color,
    list: Option<Arc<DisplayList>>,
    list_dirty: bool,
    layers: Vec<LayerTransform>,
    pending_atlas: Vec<AtlasUpdate>,
    all_atlas: Vec<AtlasUpdate>,
    revision: u64,
    gpu_id: u64,
    offscreen: Option<Offscreen>,
    rendered_viewport: Viewport,
    rendered_rev: u64,
    rendered_texture: Option<wgpu::Texture>,
}

/// 跨线程零拷贝 2D 界面纹理目标（`Clone + Send + Sync`）：
/// 由主线程的 `UiTexture` 写入最新界面帧，渲染线程在 [`crate::GpuFrameContext::render_ui_texture`] 中按需直绘为 `wgpu::Texture`。
#[derive(Clone)]
pub struct UiTextureTarget {
    inner: Arc<Mutex<UiTextureInner>>,
}

impl std::fmt::Debug for UiTextureTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("UiTextureTarget")
            .field("width", &g.viewport.width)
            .field("height", &g.viewport.height)
            .field("revision", &g.revision)
            .finish()
    }
}

impl UiTextureTarget {
    /// 创建新的 2D 界面 GPU 纹理目标
    pub fn new(viewport: Viewport, clear: Color) -> Self {
        let vp = Viewport {
            width: viewport.width.max(1),
            height: viewport.height.max(1),
            scale_factor: if viewport.scale_factor.is_finite() && viewport.scale_factor > 0.0 {
                viewport.scale_factor
            } else {
                1.0
            },
        };
        Self {
            inner: Arc::new(Mutex::new(UiTextureInner {
                viewport: vp,
                clear,
                list: None,
                list_dirty: false,
                layers: Vec::new(),
                pending_atlas: Vec::new(),
                all_atlas: Vec::new(),
                revision: 0,
                gpu_id: 0,
                offscreen: None,
                rendered_viewport: vp,
                rendered_rev: 0,
                rendered_texture: None,
            })),
        }
    }

    /// 调整物理尺寸与缩放系数
    pub fn set_viewport(&self, viewport: Viewport) {
        let vp = Viewport {
            width: viewport.width.max(1),
            height: viewport.height.max(1),
            scale_factor: if viewport.scale_factor.is_finite() && viewport.scale_factor > 0.0 {
                viewport.scale_factor
            } else {
                1.0
            },
        };
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.viewport.width != vp.width || g.viewport.height != vp.height || (g.viewport.scale_factor - vp.scale_factor).abs() > 1e-4 {
            g.viewport = vp;
            g.revision += 1;
        }
    }

    /// 修改离屏清屏底色
    pub fn set_clear(&self, clear: Color) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.clear != clear {
            g.clear = clear;
            g.revision += 1;
        }
    }

    /// 提交主线程产出的最新一帧 2D 显示列表、合成层变换与增量图集更新
    pub fn commit_frame(&self, list: Option<Arc<DisplayList>>, layers: Vec<LayerTransform>, atlas: Vec<AtlasUpdate>) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(dl) = list {
            g.list = Some(dl);
            g.list_dirty = true;
        }
        g.layers = layers;
        if !atlas.is_empty() {
            g.all_atlas.extend(atlas.iter().cloned());
            g.pending_atlas.extend(atlas);
        }
        g.revision += 1;
    }

    /// 最新已提交界面内容的单调版本号
    pub fn revision(&self) -> u64 {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).revision
    }

    /// 在渲染线程的共享 [`Gpu`] 上按需同步并零拷贝渲染 2D 界面到纹理；若内容未变则零开销复用缓存纹理
    pub(crate) fn sync_gpu(&self, gpu: &Gpu, time: f32) -> Option<(wgpu::Texture, u64)> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.revision == 0 || g.list.is_none() {
            return None;
        }
        let dev_id = gpu.id();
        if g.rendered_rev == g.revision && g.gpu_id == dev_id && let Some(tex) = g.rendered_texture.as_ref() {
            return Some((tex.clone(), g.rendered_rev));
        }

        let need_new_offscreen = g.offscreen.is_none() || g.gpu_id != dev_id;
        let viewport = g.viewport;
        let clear = g.clear;
        let list = g.list.clone()?;
        let layers = g.layers.clone();

        if need_new_offscreen {
            let mut off = Offscreen::new(gpu, viewport);
            if !g.all_atlas.is_empty() {
                off.apply_atlas(gpu, &g.all_atlas);
            }
            g.pending_atlas.clear();
            off.set_display_list(gpu, &list);
            g.list_dirty = false;
            g.gpu_id = dev_id;
            g.rendered_viewport = viewport;
            g.offscreen = Some(off);
        } else {
            let need_resize = g.rendered_viewport.width != viewport.width
                || g.rendered_viewport.height != viewport.height
                || (g.rendered_viewport.scale_factor - viewport.scale_factor).abs() > 1e-4;
            let pending = std::mem::take(&mut g.pending_atlas);
            let list_dirty = std::mem::take(&mut g.list_dirty);
            if let Some(off) = g.offscreen.as_mut() {
                if need_resize {
                    off.resize(gpu, viewport);
                }
                if !pending.is_empty() {
                    off.apply_atlas(gpu, &pending);
                }
                if list_dirty {
                    off.set_display_list(gpu, &list);
                }
            }
            if need_resize {
                g.rendered_viewport = viewport;
            }
        }

        let tex = g
            .offscreen
            .as_mut()?
            .render_to_texture(gpu, &layers, clear, Duration::from_secs_f32(time.max(0.0)))
            .clone();
        g.rendered_rev = g.revision;
        g.rendered_texture = Some(tex.clone());
        Some((tex, g.rendered_rev))
    }
}
