//! 贴在 3D 位置上的 2D 界面（标注、浮标）：每个标注跟着它的世界坐标投到屏幕上，相机转动时只改位移，不重排版。
//!
//! 相机在渲染线程上推进：渲染器每帧把相机和视口尺寸记下来（相机、视口尺寸或场景变了时），合并成一次投递交给主线程，
//! 主线程更新一个信号；所有标注的摆放一起算（投影或标注大小变了时第一个读到的标注算一次，别的用算好的），
//! 各个标注的位移、透明度绑在上面。摆放归标注元素自己持有，随界面树一起放掉。
//!
//! 可选的两件事（[`crate::Viewport3D::anchor_occlusion`]、[`crate::Viewport3D::anchor_declutter`]）：
//!
//! - **遮挡**：从相机朝标注的点打一条射线，先打到了别的物体就算被挡住，按设置变淡或藏起来；
//! - **避让**：标注互相压住时离相机近的留着、远的淡出（被挡住的排在最后）。每个标注的大小由铺在它里面的一个
//!   不拦指针的小元素量出来。已经显示的标注要被压住一截才让开、藏起来的要空出一截才回来，相机慢慢转时不会来回闪。
//!
//! 显隐都是原地淡入淡出（位置照常跟着点走），开了这两件事之一时才有过渡，平时和以前一样直接显示。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aureole::gpu::GpuSurfaceHandle;
use aureole::kinds::{AvailableSpace, KindHooks, MeasureContext, PaintContext, UpdateContext};
use aureole::prelude::*;
use aureole::{ElementKind, main_thread_sender, on_cleanup};

use crate::camera::{Camera3D, OrbitCamera};
use crate::math::{Vec2, Vec3};
use crate::renderer::Renderer3D;
use crate::scene::Scene3D;

pub(crate) struct AnchorEntry {
    pub(crate) world_pos: Box<dyn Fn() -> Option<Vec3>>,
    pub(crate) content: Element,
}

/// 标注被场景里的物体挡住时怎么显示（[`crate::Viewport3D::anchor_occlusion`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AnchorOcclusion {
    /// 照常显示（默认）
    #[default]
    Show,
    /// 变淡（还能点）：看得出它在物体后面
    Dim,
    /// 藏起来（不拦指针）
    Hide,
}

/// 标注怎么摆：遮挡和避让
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AnchorBehavior {
    pub(crate) occlusion: AnchorOcclusion,
    pub(crate) declutter: bool,
}

impl AnchorBehavior {
    fn animated(self) -> bool {
        self.occlusion != AnchorOcclusion::Show || self.declutter
    }
}

/// 投影用的一帧：相机、视口逻辑尺寸、序号（相机没变、场景变了时序号让信号更新一次）
type ProjFrame = (Camera3D, [f32; 2], u64);

/// 标注超出视口这么多逻辑像素以后不再显示
const OFFSCREEN_MARGIN: f32 = 80.0;
/// 被挡住时变淡到多少
const DIMMED: f32 = 0.35;
/// 避让的滞回：显示着的要被压住这么多才让开，藏起来的要空出这么多才回来（逻辑像素）
const HYSTERESIS: f32 = 4.0;
/// 显隐的淡入淡出
const FADE_MS: f32 = 140.0;

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// 渲染线程投递过来时按编号找到视口的投影信号（视口卸载时移除）
    static PROJ_SIGNALS: RefCell<HashMap<u64, Signal<ProjFrame>>> = RefCell::new(HashMap::new());
}

/// 主线程每次准备一帧时对一下投影（尺寸变了、相机在主线程上被改了）
#[derive(Clone, Copy)]
pub(crate) struct Projector {
    proj: Signal<ProjFrame>,
    active: bool,
}

impl Projector {
    pub(crate) fn prepare(&self, camera: &OrbitCamera, handle: &GpuSurfaceHandle) {
        if !self.active {
            return;
        }
        let size = handle.logical_size();
        if size[0] > 1.0 && size[1] > 1.0 {
            let seq = self.proj.get_untracked().2;
            self.proj.set_if_changed((camera.snapshot(), size, seq));
        }
    }

    #[cfg(feature = "editing")]
    pub(crate) fn bump(&self, camera: &OrbitCamera, handle: &GpuSurfaceHandle) {
        if !self.active {
            return;
        }
        let size = handle.logical_size();
        if size[0] > 1.0 && size[1] > 1.0 {
            let seq = self.proj.get_untracked().2.wrapping_add(1);
            self.proj.set((camera.snapshot(), size, seq));
        }
    }
}

/// 一个标注这一帧怎么摆
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placement {
    /// 屏幕位置（左上角）；跑出视口、在相机后面、点没有了时是 `None`
    screen: Option<Vec2>,
    opacity: f32,
    /// 拦不拦指针
    interactive: bool,
}

impl Placement {
    const GONE: Self = Self { screen: None, opacity: 0.0, interactive: false };
}

pub(crate) struct Anchors {
    entries: Vec<AnchorEntry>,
    proj: Signal<ProjFrame>,
    token: u64,
    scene: Scene3D,
    behavior: AnchorBehavior,
}

impl Anchors {
    pub(crate) fn new(entries: Vec<AnchorEntry>, camera: &OrbitCamera, scene: Scene3D, behavior: AnchorBehavior) -> Self {
        let proj = signal((camera.snapshot(), [0.0, 0.0], 0));
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        if !entries.is_empty() {
            PROJ_SIGNALS.with(|m| m.borrow_mut().insert(token, proj));
            on_cleanup(move || {
                PROJ_SIGNALS.with(|m| m.borrow_mut().remove(&token));
            });
        }
        Self { entries, proj, token, scene, behavior }
    }

    /// 渲染线程每帧相机、尺寸或场景变了时记下来，合并成一次投递交给主线程
    pub(crate) fn install(&self, renderer: Renderer3D, camera: &OrbitCamera) -> Renderer3D {
        if self.entries.is_empty() {
            return renderer;
        }
        let token = self.token;
        let sender = main_thread_sender();
        let pending = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new((camera.snapshot(), [0.0_f32, 0.0], 0u64)));
        let seq = Arc::new(AtomicU64::new(1));
        renderer.with_camera_frame_hook(move |cam, size, _t| {
            let tick = seq.fetch_add(1, Ordering::Relaxed);
            *crate::lock(&latest) = (cam, size, tick);
            if !pending.swap(true, Ordering::AcqRel) {
                let pending = Arc::clone(&pending);
                let latest = Arc::clone(&latest);
                let _ = sender.send(move || {
                    pending.store(false, Ordering::Release);
                    let frame = *crate::lock(&latest);
                    PROJ_SIGNALS.with(|m| {
                        if let Some(sig) = m.borrow().get(&token).copied() {
                            sig.set_if_changed(frame);
                        }
                    });
                });
            }
        })
    }

    /// 主线程上准备每一帧时用的那一小份（标注层本身之后要交给界面树）
    pub(crate) fn projector(&self) -> Projector {
        Projector { proj: self.proj, active: !self.entries.is_empty() }
    }

    /// 每个标注一个绝对定位的容器：位移、透明度跟着这一帧的摆放
    pub(crate) fn into_layers(self) -> Vec<Element> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let Self { entries, proj, scene, behavior, .. } = self;
        let (worlds, contents): (Vec<_>, Vec<_>) = entries.into_iter().map(|e| (e.world_pos, e.content)).unzip();
        let sizes: Rc<Vec<Cell<[f32; 2]>>> = Rc::new(contents.iter().map(|_| Cell::new([0.0; 2])).collect());
        let sized = signal(0u64);
        let layout = Rc::new(Layout { worlds, sizes: Rc::clone(&sizes), scene, behavior, shown: RefCell::new(Vec::new()), cache: RefCell::new(None) });
        contents
            .into_iter()
            .enumerate()
            .map(|(i, content)| {
                let layout = Rc::clone(&layout);
                let at = move || {
                    let frame = proj.get();
                    let sized = if behavior.declutter { sized.get() } else { 0 };
                    layout.placement(frame, sized, i)
                };
                let (at_x, at_y, at_o, at_h) = (at.clone(), at.clone(), at.clone(), at);
                let mut layer = rect()
                    .position(px(0.0), px(0.0))
                    .translation_x(move || at_x().screen.map_or(-10000.0, |p| p.x))
                    .translation_y(move || at_y().screen.map_or(-10000.0, |p| p.y))
                    .opacity(move || at_o().opacity)
                    .hit_test(move || if at_h().interactive { HitTest::ChildrenOnly } else { HitTest::None })
                    .child(content);
                if behavior.declutter {
                    layer = layer.child(size_probe(Rc::clone(&sizes), i, sized));
                }
                if behavior.animated() {
                    layer = layer.transition(Property::Opacity, Tween::new(ms(FADE_MS)).ease_out());
                }
                layer.into_element()
            })
            .collect()
    }
}

/// 一起摆所有标注要用的
struct Layout {
    worlds: Vec<Box<dyn Fn() -> Option<Vec3>>>,
    /// 量出来的各个标注的大小（还没量到时是零）
    sizes: Rc<Vec<Cell<[f32; 2]>>>,
    scene: Scene3D,
    behavior: AnchorBehavior,
    /// 上一次避让以后哪些显示着（滞回用）
    shown: RefCell<Vec<bool>>,
    /// 算好的摆放和按什么算的（投影、标注大小的版本）：同一帧里别的标注直接用
    cache: RefCell<Option<(ProjFrame, u64, Vec<Placement>)>>,
}

impl Layout {
    /// 第 `index` 个标注这一帧怎么摆（投影或标注大小变了时重新摆所有的）
    fn placement(&self, frame: ProjFrame, sized: u64, index: usize) -> Placement {
        let mut cache = self.cache.borrow_mut();
        if !cache.as_ref().is_some_and(|(f, s, _)| *f == frame && *s == sized) {
            *cache = Some((frame, sized, self.place(frame)));
        }
        cache.as_ref().and_then(|(_, _, p)| p.get(index).copied()).unwrap_or(Placement::GONE)
    }

    fn place(&self, (camera, size, _): ProjFrame) -> Vec<Placement> {
        if size[0] <= 1.0 || size[1] <= 1.0 {
            return vec![Placement::GONE; self.worlds.len()];
        }
        let query = (self.behavior.occlusion != AnchorOcclusion::Show).then(|| self.scene.query());
        // 先算每个点：屏幕位置、离相机多远、被没被挡住
        let points: Vec<Option<(Vec2, f32, bool)>> = self
            .worlds
            .iter()
            .map(|world| {
                let world = world()?;
                let p = camera.world_to_screen(world, size)?;
                let inside = p.x >= -OFFSCREEN_MARGIN && p.y >= -OFFSCREEN_MARGIN && p.x <= size[0] + OFFSCREEN_MARGIN && p.y <= size[1] + OFFSCREEN_MARGIN;
                if !inside {
                    return None;
                }
                let ray = camera.screen_to_ray(p, size);
                let depth = (world - ray.origin).dot(ray.direction);
                let occluded = query.as_ref().is_some_and(|q| q.pick_ray(ray).is_some_and(|hit| hit.distance < depth - (depth * 0.01).max(1e-3)));
                Some((p, depth, occluded))
            })
            .collect();
        let mut placements: Vec<Placement> = points
            .iter()
            .map(|point| match *point {
                None => Placement::GONE,
                Some((p, _, true)) => match self.behavior.occlusion {
                    AnchorOcclusion::Hide => Placement { screen: Some(p), opacity: 0.0, interactive: false },
                    _ => Placement { screen: Some(p), opacity: DIMMED, interactive: true },
                },
                Some((p, _, false)) => Placement { screen: Some(p), opacity: 1.0, interactive: true },
            })
            .collect();
        if self.behavior.declutter {
            self.declutter(&points, &mut placements);
        }
        placements
    }

    /// 重叠的让开：没被挡住的在前、离相机近的在前，依次放，压住已经放下的就淡出
    fn declutter(&self, points: &[Option<(Vec2, f32, bool)>], placements: &mut [Placement]) {
        let mut shown = self.shown.borrow_mut();
        shown.resize(points.len(), true);
        let mut order: Vec<usize> = (0..points.len()).filter(|&i| placements[i].opacity > 0.0).collect();
        order.sort_by(|&a, &b| {
            let (Some((_, da, oa)), Some((_, db, ob))) = (points[a], points[b]) else { return std::cmp::Ordering::Equal };
            oa.cmp(&ob).then(da.total_cmp(&db)).then(a.cmp(&b))
        });
        let mut placed: Vec<[f32; 4]> = Vec::with_capacity(order.len());
        let mut keep = vec![false; points.len()];
        for i in order {
            let (Some((p, _, _)), [w, h]) = (points[i], self.sizes[i].get()) else { continue };
            let rect = [p.x, p.y, p.x + w.max(1.0), p.y + h.max(1.0)];
            // 显示着的缩一圈再比（压住一点不让开），藏着的放一圈再比（空出一截才回来）
            let grow = if shown[i] { -HYSTERESIS } else { HYSTERESIS };
            let test = [rect[0] - grow, rect[1] - grow, rect[2] + grow, rect[3] + grow];
            if placed.iter().any(|r| overlaps(r, &test)) {
                placements[i] = Placement { opacity: 0.0, interactive: false, ..placements[i] };
            } else {
                placed.push(rect);
                keep[i] = true;
            }
        }
        // 跑出视口的下次回来时按新出现的算（要空出一截）
        for (i, s) in shown.iter_mut().enumerate() {
            *s = keep[i];
        }
    }
}

fn overlaps(a: &[f32; 4], b: &[f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// 铺满标注容器、不拦指针的小元素：量出标注的大小（变了时记下、让避让重算）
fn size_probe(sizes: Rc<Vec<Cell<[f32; 2]>>>, index: usize, sized: Signal<u64>) -> Element {
    Element::from_kind(SizeProbe { sizes, index, sized }).position(px(0.0), px(0.0)).full_size(true).hit_test(HitTest::None)
}

struct SizeProbe {
    sizes: Rc<Vec<Cell<[f32; 2]>>>,
    index: usize,
    sized: Signal<u64>,
}

impl ElementKind for SizeProbe {
    fn name(&self) -> &'static str {
        "scene3d.anchor_size"
    }

    fn hooks(&self) -> KindHooks {
        KindHooks::UPDATE
    }

    fn measure(&mut self, _: &mut MeasureContext, _: [Option<f32>; 2], _: [AvailableSpace; 2]) -> [f32; 2] {
        [0.0, 0.0]
    }

    /// 什么都不画
    fn paint(&mut self, _: &mut PaintContext) {}

    fn update(&mut self, cx: &mut UpdateContext) {
        let size = cx.size();
        if self.sizes[self.index].replace(size) != size {
            self.sized.update(|n| *n = n.wrapping_add(1));
        }
    }
}
