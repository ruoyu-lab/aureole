//! 视图只保存显示差异。几何、资源、历史、空间树和批量提交闸门都属于同一场景。

use std::sync::{Arc, Mutex, Weak};

use aureole::gpu::GpuSurfaceHandle;
use super::{ClipBox, ClipPlane, DVec3, GroundGrid, ResolvedClipPlane, Scene3D, SceneQuery, SceneVersions, ShadingMode};

/// 单个视图的完整剖切条件。空值表示显示整个场景。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewClipping {
    /// 附加平面，规则同 [`Scene3D::set_clip_planes`]
    pub planes: Vec<ClipPlane>,
    /// 可选剖切盒
    pub clip_box: Option<ClipBox>,
}

impl ViewClipping {
    pub(crate) fn resolve(&self) -> Vec<ResolvedClipPlane> {
        ResolvedClipPlane::resolve(&self.planes, self.clip_box)
    }
}

/// [`Scene3D::view`] 的显示选项。默认跟随场景，局部设置不进入编辑历史。
#[derive(Clone, Debug, PartialEq)]
pub struct ViewOptions3D {
    /// 覆盖场景着色方式
    pub shading: Option<ShadingMode>,
    /// 覆盖场景地面网格
    pub grid: Option<GroundGrid>,
    /// 覆盖场景剖切。坐标相对设置时的场景原点，切换原点后保持绝对位置。
    pub clipping: Option<ViewClipping>,
    /// 显示选中和悬停轮廓
    pub show_selection: bool,
    /// 显示编辑笼和辅助线点
    pub show_overlays: bool,
}

impl Default for ViewOptions3D {
    fn default() -> Self {
        Self { shading: None, grid: None, clipping: None, show_selection: true, show_overlays: true }
    }
}

impl ViewOptions3D {
    /// 关掉选中、悬停、编辑笼和临时标记
    pub fn clean() -> Self {
        Self { show_selection: false, show_overlays: false, ..Self::default() }
    }

    pub(crate) fn relevant(&self, mut versions: SceneVersions) -> SceneVersions {
        if self.shading.is_some() {
            versions.shading = 0;
        }
        if self.grid.is_some() {
            versions.grid = 0;
        }
        if !self.show_selection {
            versions.selection = 0;
        }
        if !self.show_overlays {
            versions.overlays = 0;
        }
        if self.clipping.is_some() {
            versions.clipping = 0;
        }
        versions
    }
}

#[derive(Default)]
pub(crate) struct ViewState {
    pub(crate) revision: u64,
    pub(crate) options: ViewOptions3D,
    origin: DVec3,
    query: Weak<SceneQuery>,
}

impl ViewState {
    pub(crate) fn at(&self, origin: DVec3) -> ViewOptions3D {
        let mut options = self.options.clone();
        if let Some(clip) = &mut options.clipping && origin != self.origin {
            let shift = (origin - self.origin).as_vec3();
            for p in &mut clip.planes {
                p.distance -= p.normal.dot(shift);
            }
            if let Some(b) = &mut clip.clip_box {
                b.transform.translation -= shift;
            }
        }
        options
    }

    fn key(&self, versions: SceneVersions) -> (u64, SceneVersions) {
        (self.revision, self.options.relevant(versions))
    }
}

pub(super) struct Watcher {
    pub(super) token: u64,
    pub(super) handle: GpuSurfaceHandle,
    view: Arc<Mutex<ViewState>>,
    last: (u64, SceneVersions),
}

impl Watcher {
    pub(super) fn new(scene: &Scene3D, token: u64, handle: GpuSurfaceHandle) -> Self {
        let versions = scene.versions();
        let last = crate::lock(&scene.view_state).key(versions);
        Self { token, handle, view: scene.view_state.clone(), last }
    }

    pub(super) fn changed(&mut self, versions: SceneVersions) -> bool {
        let key = crate::lock(&self.view).key(versions);
        std::mem::replace(&mut self.last, key) != key
    }
}

impl Scene3D {
    /// 从同一场景创建独立视图，可直接交给视口、离屏渲染、拾取与框选。
    /// `clone()` 共享视图配置，`view()` 创建新配置。节点、材质、全局设置等写入仍作用于同一场景。
    pub fn view(&self, options: ViewOptions3D) -> Self {
        let state = ViewState { options, origin: self.origin(), ..ViewState::default() };
        Self { inner: self.inner.clone(), shared: self.shared.clone(), view_state: Arc::new(Mutex::new(state)) }
    }

    /// 读取本视图的局部设置。全局设置由场景上的对应方法读写。
    pub fn view_options(&self) -> ViewOptions3D {
        let origin = self.origin();
        crate::lock(&self.view_state).at(origin)
    }

    /// 只唤醒使用这一份视图配置的视口。内容相同时不改版本。
    pub fn set_view_options(&self, options: ViewOptions3D) {
        let origin = self.origin();
        let mut state = crate::lock(&self.view_state);
        if state.at(origin) == options {
            return;
        }
        state.origin = origin;
        state.options = options;
        state.revision += 1;
        drop(state);
        self.notify();
    }

    pub(super) fn apply_view(&self, shared: Arc<SceneQuery>) -> Arc<SceneQuery> {
        let mut state = crate::lock(&self.view_state);
        if state.options.clipping.is_none() && state.revision == 0 {
            return shared;
        }
        let revision = shared.revision + state.revision;
        if let Some(cached) = state.query.upgrade() && cached.revision == revision {
            return cached;
        }
        let mut local = (*shared).clone();
        local.revision = revision;
        if let Some(clip) = state.at(shared.origin).clipping {
            local.clip_planes = clip.resolve();
        }
        let view = Arc::new(local);
        state.query = Arc::downgrade(&view);
        view
    }
}
