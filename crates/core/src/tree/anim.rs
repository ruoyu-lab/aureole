//! 动画：元素上声明的属性动画（动画槽）、在动的动画、退场、布局位置的过渡和这一帧的时刻，
//! 以及每帧采样动画、改动画目标、开始和结束退场。
//!
//! 每个动画槽 [`AnimSlot`] 有一条按时间求值的轨道（[`CurveTrack`]：弹簧或补间）：每帧按这一帧的动画时间采样，
//! 不逐帧累加；改目标在"此刻"（[`AnimState::now`]）换锚点，位置连续，弹簧的速度也连续。
//! 合成层的变换和透明度把轨道整份交给渲染线程，两边按同一个时刻采样，值一样。
//! [`AnimState`] 的字段私有，别的模块通过方法登记要采样的动画、读时刻。

use std::mem;

use animation::{Curve, CurveTrack, MAX_COMPONENTS, TrackState, Track, Tween};

use super::{ChildSlot, Leave, NodeId, Tree, layer_key, timeline};
use crate::property::{Mix, PropId, PropertyValue};
use crate::compositor::{LayerTrack, is_compositor};
use crate::layout::Length;
use crate::layout_types::LengthPercentage;
use crate::geometry::Rect;

/// 这一帧的时刻和在动的动画
#[derive(Default)]
pub(super) struct AnimState {
    /// 这一帧的宿主时刻（显示链接给的预计上屏时刻，测试工具里是虚拟时间），秒；还没出过帧时是 `None`
    host: Option<f64>,
    /// 这一帧的动画时间：宿主时刻经动画时钟（[`crate::clock`]）换算，秒
    time: Option<f64>,
    /// 正在运动的动画：(节点, 动画下标)
    active: Vec<(NodeId, usize)>,
    /// 正在退场的节点
    exiting: Vec<NodeId>,
    /// 等退场的节点卸载的（[`crate::Element::child_keyed`]）：节点卸载以后加一
    exit_waiters: Vec<(NodeId, reactive::Signal<u64>)>,
    /// 声明了 [`Property::LayoutPosition`] 的元素和它上次相对父元素的布局位置
    slides: Vec<(NodeId, Option<[f32; 2]>)>,
    /// 上一帧结束时还在动的动画数（含时间线、拖放的影子、共享元素的飞行），见 [`super::FrameStats::animations`]
    moving: usize,
    /// 有刚启动或刚改目标、还没采样过第一帧的动画：下一帧要立刻出（即使它带帧率上限）
    dirty: bool,
    /// 看到的动画时钟拖动过几次：拖过（时间跳了，可能往回跳）时所有的轨道重新采样一遍
    seeks: u64,
}

impl AnimState {
    /// 这一帧的宿主时刻（还没推进过时是 0）：滚动、插入点闪烁这些不跟动画时钟走的用它
    pub(super) fn host(&self) -> f64 {
        self.host.unwrap_or(0.0)
    }

    /// 上一帧的宿主时刻，还没推进过时是 `None`
    pub(super) fn last_host(&self) -> Option<f64> {
        self.host
    }

    /// 一帧开始：宿主时刻是 `host`，返回这一帧的动画时间（按动画时钟换算）
    pub(super) fn tick(&mut self, host: f64) -> f64 {
        let time = crate::clock::frame(host);
        self.host = Some(host);
        self.time = Some(time);
        time
    }

    /// 这一帧的动画时间（还没推进过时是 0）：每帧按它采样轨道
    pub(super) fn time(&self) -> f64 {
        self.time.unwrap_or(0.0)
    }

    /// 此刻的动画时间：改目标、开始飞、开始落这些从它起算。帧里面就是这一帧的时间；帧与帧之间（事件处理器、定时器里）
    /// 是统一时钟的读数，但不早于这一帧（帧的时刻是预计上屏的时刻，常常比读数晚）：从屏幕上最近的样子出发，不回到它之前。
    /// 主线程卡住之后、画面静止很久之后才改的目标从改的那一刻起算，不会一上来就跳过一大段
    pub(super) fn now(&self) -> f64 {
        let host = crate::timer::now().max(self.host.unwrap_or(f64::NEG_INFINITY));
        crate::clock::time_at(host)
    }

    /// 这个动画开始运动，每帧推进它
    pub(super) fn queue(&mut self, id: NodeId, index: usize) {
        self.active.push((id, index));
        self.dirty = true;
    }

    /// 这个动画停下了（或者被换掉），不再推进
    pub(super) fn dequeue(&mut self, id: NodeId, index: usize) {
        self.active.retain(|&entry| entry != (id, index));
    }

    /// 正在运动的动画
    pub(super) fn active(&self) -> &[(NodeId, usize)] {
        &self.active
    }

    /// 正在退场的节点
    pub(super) fn exiting(&self) -> &[NodeId] {
        &self.exiting
    }

    /// 有刚改过目标、还没采样过第一帧的动画
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// 标脏（刚改目标或开始退场，需立即出第一帧）
    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// 这一帧已经推进过在动的动画
    pub(super) fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// 登记要做布局位置过渡的元素
    pub(super) fn track_slide(&mut self, id: NodeId) {
        self.slides.push((id, None));
    }

    /// 有没有要做布局位置过渡的元素
    pub(super) fn sliding(&self) -> bool {
        !self.slides.is_empty()
    }

    /// 这一帧结束时还在动的动画数
    pub(super) fn set_moving(&mut self, moving: usize) {
        self.moving = moving;
    }

    /// 还有动画要推进：上一帧结束时还在动的、在动的属性动画、在退场的。动画时钟停着时什么都不会动，不算
    pub(super) fn busy(&self) -> bool {
        (self.moving > 0 || !self.active.is_empty() || !self.exiting.is_empty()) && crate::clock::running()
    }

    /// 新的元素树：从此刻的动画时钟看起
    pub(super) fn new() -> Self {
        Self { seeks: crate::clock::seeks(), ..Self::default() }
    }

    /// 动画时钟拖动过以后的第一帧：记下来，返回 `true`（暂停、继续、改倍速时时间是连续的，不用重新采样）
    pub(super) fn take_seek(&mut self) -> bool {
        let seeks = crate::clock::seeks();
        seeks != std::mem::replace(&mut self.seeks, seeks)
    }
}

/// 元素上声明的一个属性动画
pub(super) struct AnimSlot {
    pub(super) property: PropId,
    pub(super) curve: Curve,
    /// 收到第一个值时创建；初始值不做动画
    pub(super) track: Option<CurveTrack>,
    /// 是否已在 `Tree::active` 里（轨道还在动）
    pub(super) queued: bool,
    /// 渐变、几层投影、内阴影、滤镜参与的过渡：`track` 是 0 -> 1 的进度，值是两端的混合
    pub(super) mix: Option<Box<Mix>>,
    /// 布局位置的过渡此刻的值（离新的布局位置还差多少）：绘制、命中测试读它（别的属性的值直接写进节点）
    pub(super) slide: [f32; 2],
}

impl AnimSlot {
    pub(super) fn new(property: PropId, curve: Curve) -> Self {
        Self { property, curve, track: None, queued: false, mix: None, slide: [0.0; 2] }
    }

    /// 新的轨道，静止在 `value`
    fn rest(&self, value: &[f32]) -> CurveTrack {
        CurveTrack::new(self.curve, value, self.property.tolerance())
    }
}

/// 没有为退场属性声明曲线时用的默认曲线
const EXIT_CURVE: Tween = Tween::new(std::time::Duration::from_millis(200)).ease_out();

thread_local! {
    /// 大于 0 时，属性变化不做动画，直接跳到新值（见 [`without_animation`]）
    static WITHOUT_ANIMATION: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// 在 `f` 里引起的属性变化不做动画，直接跳到新值，即使属性声明了 [`crate::Element::transition`]。
/// "引起的"包括 `f` 里写信号以后要更新的绑定，以及它们再引起的更新：在处理器的批量更新里，这些更新在返回前就做完；
/// 在副作用里调用时，它们要等正在执行的副作用跑完才轮到，到时照样不做动画。用来"先复位、再播放"：
///
/// ```no_run
/// # use aureole::prelude::*;
/// # let (seed, drawn) = (signal(0), signal(true));
/// aureole::without_animation(|| {
///     seed.update(|s| *s += 1);
///     drawn.set(false); // 描线进度直接回到 0
/// });
/// drawn.set(true); // 再从 0 描到 1
/// ```
pub fn without_animation<R>(f: impl FnOnce() -> R) -> R {
    WITHOUT_ANIMATION.with(|depth| depth.set(depth.get() + 1));
    // 写入带标记：排进来的绑定执行时不做动画，哪怕要等别的副作用跑完（在副作用里调用时下面的 flush 什么也不做）
    let result = reactive::tagged_writes(f);
    WITHOUT_ANIMATION.with(|depth| depth.set(depth.get() - 1));
    // 处理器在批量更新里，副作用要等处理器结束才执行；这里先执行。之前排着的、和 `f` 无关的副作用不带标记，照常做动画
    reactive::flush_effects();
    result
}

/// 在 `f` 里的写入不做动画（覆盖层用）。和 [`without_animation`] 不同，不执行积压的副作用
#[cfg_attr(not(any(test, feature = "inspect")), allow(dead_code, reason = "供属性覆盖层、开发工具（inspect 特性）与测试使用"))]
pub(super) fn instantly<R>(f: impl FnOnce() -> R) -> R {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            WITHOUT_ANIMATION.with(|depth| depth.set(depth.get() - 1));
        }
    }
    WITHOUT_ANIMATION.with(|depth| depth.set(depth.get() + 1));
    let _restore = Restore;
    f()
}

/// 当前是否处于 [`without_animation`] 抑制动画的上下文中（包括其触发的带标记副作用）
pub fn animations_disabled() -> bool {
    WITHOUT_ANIMATION.with(|depth| depth.get() > 0) || reactive::is_tagged_update()
}

/// 系统打开了"减少动态效果"（不订阅：在绑定的副作用里读也不建立依赖）
pub(super) fn is_motion_reduced() -> bool {
    reactive::untracked(crate::system::is_motion_reduced)
}

impl Tree {
    /// 动画时钟拖动过（比如拖回去了）：停下的轨道在新的时刻可能还在动，所有的轨道都重新采样一遍（只在拖动之后做一次）
    pub(super) fn requeue_animations(&mut self) {
        let ids: Vec<NodeId> = self.nodes.keys().collect();
        for id in ids {
            for (index, slot) in self.nodes[id].animations.iter_mut().enumerate() {
                if slot.track.is_some() && !slot.queued {
                    slot.queued = true;
                    self.anim.queue(id, index);
                }
            }
        }
    }

    /// 每帧：在动的动画按这一帧的动画时间 `t` 采样，写进节点；停下的不再采样
    pub(super) fn step_animations(&mut self, t: f64) {
        if self.anim.active.is_empty() {
            return;
        }
        let mut active = mem::take(&mut self.anim.active);
        let mut out = [0.0; MAX_COMPONENTS];
        active.retain(|&(id, index)| {
            let Some(node) = self.nodes.get_mut(id) else { return false };
            let layer = node.layer;
            let Some(slot) = node.animations.get_mut(index) else { return false };
            let Some(track) = &slot.track else { return false };
            let len = track.len();
            let moving = track.sample(t, &mut out) == TrackState::Moving;
            slot.queued = moving;
            let value = match &slot.mix {
                // 停稳时正好是目标；目标是纯色、一层外投影时回到按分量做动画
                Some(_) if !moving => settle_mix(slot),
                Some(mix) => mix.at(out[0]),
                None => PropertyValue::from_components(slot.property, &out[..len]),
            };
            let property = slot.property;
            if property == PropId::LAYOUT_POSITION {
                // 同一宿主时刻可能有多遍写回，位置没变就不再提交。
                if slot.slide != [out[0], out[1]] {
                    slot.slide = [out[0], out[1]];
                    self.commit.offset(layer_key(id), node.layer_offset());
                    self.paint.mark_worlds();
                }
                if !moving {
                    self.accessibility.touch(id);
                }
                return moving;
            }
            if layer && (property == PropId::BLUR || property == PropId::FILTER) {
                // 分组的模糊、滤镜由渲染线程推进上屏：主线程只记下当前值，不重建图元。
                // 停下时重画一次，显示列表里的分组换成最终的值（合成器不再给变化，外面的分组又能用缓存）
                node.set_value(property, value);
                if !moving {
                    self.paint.invalidate_by(Some(id), super::paint::PaintWhy::Property(property));
                }
                return moving;
            }
            if layer && is_compositor(property) {
                // 合成层的变换、透明度由渲染线程推进上屏；主线程只记下当前值，
                // 用于命中测试和判断退场结束，不重建图元
                if node.set_value(property, value) && property != PropId::OPACITY {
                    self.paint.mark_worlds();
                }
                // 无障碍树里的变换在动画停下时才更新
                if !moving {
                    self.accessibility.touch(id);
                }
            } else {
                self.write(id, property, value);
            }
            moving
        });
        active.append(&mut self.anim.active);
        self.anim.active = active;
    }

    /// 重新布局之后：声明了 [`Property::LayoutPosition`] 的元素相对父元素的位置变了，就从原来的位置滑过去
    /// （动画的值是离新位置还差多少，平移到原来的位置再向 0 运动；正在滑的接着滑，速度不变）。
    /// `animate` 为假（只是窗口大小变了）或者系统要求减少动态效果时直接跟上，只记下新位置
    pub(super) fn detect_slides(&mut self, animate: bool) {
        let animate = animate && !animations_disabled() && !reactive::untracked(crate::system::is_motion_reduced);
        let time = self.anim.now();
        let mut slides = mem::take(&mut self.anim.slides);
        slides.retain_mut(|(id, last)| {
            let Some(node) = self.nodes.get(*id) else { return false };
            let Some(layout) = self.layout.try_get(node.layout) else { return true };
            let at = self.inline_position(*id).unwrap_or_default();
            let now = [at[0] + layout.location.x, at[1] + layout.location.y];
            let Some(before) = last.replace(now) else { return true };
            if !animate || before == now || node.exiting {
                return true;
            }
            let id = *id;
            let node = &mut self.nodes[id];
            let Some(index) = node.animations.iter().position(|s| s.property == PropId::LAYOUT_POSITION) else { return false };
            let slot = &mut node.animations[index];
            if slot.track.is_none() {
                slot.track = Some(slot.rest(&[0.0, 0.0]));
            }
            let track = slot.track.as_mut().expect("刚放进去");
            // 从此刻的位置平移到原来在屏幕上的地方，保留速度接着向 0 走
            track.shift(time, &[before[0] - now[0], before[1] - now[1]]);
            let mut out = [0.0; MAX_COMPONENTS];
            track.sample(time, &mut out);
            slot.slide = [out[0], out[1]];
            #[cfg(feature = "inspect")]
            let noted = track.clone();
            if !slot.queued {
                slot.queued = true;
                self.anim.queue(id, index);
            } else {
                self.anim.mark_dirty();
            }
            self.commit.offset(layer_key(id), node.layer_offset());
            self.paint.mark_worlds();
            #[cfg(feature = "inspect")]
            self.note_animation(id, PropId::LAYOUT_POSITION, &noted, time, &[out[0], out[1]]);
            true
        });
        slides.append(&mut self.anim.slides);
        self.anim.slides = slides;
    }

    pub(crate) fn has_exit(&self, id: NodeId) -> bool {
        let Some(cold) = self.nodes.cold(id) else { return false };
        if !cold.exit.is_empty() {
            return true;
        }
        cold.delegate_exit
            && self.nodes.get(id).is_some_and(|node| node.children.iter().any(|&child| self.has_exit(child)))
    }

    /// 节点（或委托退场的直接子元素）上是否还有未停下的动画
    pub(super) fn is_exit_animating(&self, id: NodeId) -> bool {
        let Some(node) = self.nodes.get(id) else { return false };
        if node.animations.iter().any(|slot| slot.queued) {
            return true;
        }
        self.nodes.cold(id).is_some_and(|cold| cold.delegate_exit)
            && node.children.iter().any(|&child| self.is_exit_animating(child))
    }

    /// 开始退场：把声明的属性过渡到退场值，动画都停下后由 `finish_exits` 卸载
    pub(crate) fn begin_exit(&mut self, id: NodeId) {
        if self.nodes.contains_key(id) {
            super::stylesheet::freeze_subtree(self, id);
            self.start_exit(id);
            self.anim.exiting.push(id);
            self.anim.mark_dirty();
        }
    }

    /// 退场动画：不再参与交互，属性过渡到退场值（不负责卸载）
    pub(super) fn start_exit(&mut self, id: NodeId) {
        // 退场动画从屏幕上此刻的样子出发
        self.sync_timeline_layers();
        let Some(node) = self.nodes.get_mut(id) else { return };
        node.exiting = true;
        let (exit, delegate_exit) = self.nodes.cold(id).map_or_else(
            || (Vec::new(), false),
            |cold| (cold.exit.clone(), cold.delegate_exit),
        );
        self.accessibility_touch_parent(id);
        // 共享元素开始退场就算离开：接替它的元素马上从它此刻的位置飞过去
        self.depart_subtree(id);
        // 退场的元素不再参与交互：它的处理器和信号已随作用域释放，不能再收到事件。
        // 焦点、悬停、按下、拖选、拖动、拖放里指向它（或它的子孙）的都清掉
        if self.forget_nodes(Leave::Exit(id)) {
            self.paint.invalidate_by(Some(id), super::paint::PaintWhy::Exit);
        }
        // 包装容器委托子元素退场时，把自己正在滑的过渡（如 reorderable 的纵向让位）定格在此刻的位置，
        // 保证退场行停在原处，且不会拖住卸载时机
        if delegate_exit {
            let now = self.anim.now();
            let freeze: Vec<usize> = self.nodes[id]
                .animations
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.queued && !exit.iter().any(|(p, _, _)| *p == slot.property))
                .map(|(i, _)| i)
                .collect();
            for index in freeze {
                let (property, layer) = (self.nodes[id].animations[index].property, self.nodes[id].layer);
                let mut out = [0.0; MAX_COMPONENTS];
                if let Some(track) = self.nodes[id].animations[index].track.as_mut() {
                    let len = track.len();
                    track.sample(now, &mut out);
                    track.jump(&out[..len]);
                    if layer && is_compositor(property) {
                        self.commit.track(LayerTrack::new(layer_key(id), property, track.clone()));
                    }
                    let value = PropertyValue::from_components(property, &out[..len]);
                    if self.nodes[id].set_value(property, value) && property != PropId::OPACITY {
                        self.paint.mark_worlds();
                    }
                }
                self.nodes[id].animations[index].queued = false;
                self.anim.dequeue(id, index);
            }
        }
        for (property, value, exit_curve) in exit {
            // 没有为这个属性声明曲线：补一个，从当前值出发
            let current = self.current_value(id, property);
            let node = &mut self.nodes[id];
            let index = match node.animations.iter().position(|slot| slot.property == property) {
                Some(index) => index,
                None => {
                    let curve = exit_curve.unwrap_or(EXIT_CURVE.into());
                    node.animations.push(AnimSlot::new(property, curve));
                    node.animations.len() - 1
                }
            };
            let slot = &mut node.animations[index];
            // 退场有自己的曲线：从当前值重新开始（进行中的入场动画停在这里）
            if let Some(curve) = exit_curve
                && curve != slot.curve
            {
                slot.curve = curve;
                slot.track = None;
                slot.mix = None;
                if mem::take(&mut slot.queued) {
                    self.anim.active.retain(|&entry| entry != (id, index));
                }
            }
            let slot = &mut self.nodes[id].animations[index];
            if slot.track.is_none() {
                if !current.is_simple() {
                    // 渐变、几层投影按进度混合：先停在当前的值上
                    slot.track = Some(slot.rest(&[1.0]));
                    slot.mix = Some(Box::new(Mix::new(current.clone(), current)));
                } else {
                    let mut components = [0.0; MAX_COMPONENTS];
                    let len = current.to_components(&mut components);
                    slot.track = Some(slot.rest(&components[..len]));
                }
            }
            self.set_property(id, property, value);
        }
        if delegate_exit {
            let children: Vec<NodeId> = self.nodes[id].children.iter().copied().collect();
            for child in children {
                if self.has_exit(child) {
                    self.start_exit(child);
                }
            }
        }
    }

    /// 节点还在树里（退场中的也算）
    pub(crate) fn is_mounted(&self, id: NodeId) -> bool {
        self.nodes.contains_key(id)
    }

    /// 退场的 `id` 卸载以后（退场动画播完，或者跟着祖先卸载了）把 `done` 加一（帧末尾、释放借用以后写）
    pub(crate) fn wait_for_exit(&mut self, id: NodeId, done: reactive::Signal<u64>) {
        self.anim.exit_waiters.push((id, done));
    }

    /// 动画都停下的退场节点：从父元素里移除并卸载
    pub(super) fn finish_exits(&mut self) {
        if self.anim.exiting.is_empty() {
            return;
        }
        let exiting = mem::take(&mut self.anim.exiting);
        for id in exiting {
            let Some(node) = self.nodes.get(id) else { continue };
            if self.is_exit_animating(id) {
                self.anim.exiting.push(id);
                continue;
            }
            if let Some(parent) = node.parent.filter(|&p| self.nodes.contains_key(p)) {
                for slot in self.nodes.cold_mut(parent).map_or(&mut [][..], |cold| &mut cold.slots[..]) {
                    if let ChildSlot::Dynamic(children) = slot {
                        children.retain(|&child| child != id);
                    }
                }
                self.rebuild_children(parent);
            }
            self.unmount(id);
        }
    }

    /// 属性的当前值（退场动画的起点）
    pub(super) fn current_value(&self, id: NodeId, property: PropId) -> PropertyValue {
        let node = &self.nodes[id];
        let p = &node.paint;
        match property {
            PropId::BACKGROUND => PropertyValue::from(p.background.clone()),
            PropId::BORDER_COLOR => PropertyValue::from(p.border_fill()),
            PropId::COLOR => PropertyValue::from(p.color.clone()),
            PropId::SHADOW => PropertyValue::from(p.shadows()),
            PropId::BORDER_WIDTH => PropertyValue::Float(p.border_width),
            PropId::RADIUS | PropId::RADIUS_TOP_LEFT => PropertyValue::Float(p.radii[0]),
            PropId::RADIUS_TOP_RIGHT => PropertyValue::Float(p.radii[1]),
            PropId::RADIUS_BOTTOM_RIGHT => PropertyValue::Float(p.radii[2]),
            PropId::RADIUS_BOTTOM_LEFT => PropertyValue::Float(p.radii[3]),
            PropId::OPACITY => PropertyValue::Float(p.opacity),
            PropId::SCALE => PropertyValue::Float(p.scale),
            PropId::ROTATION => PropertyValue::Float(p.rotation),
            PropId::TRANSLATION_X => PropertyValue::Float(p.translate[0]),
            PropId::TRANSLATION_Y => PropertyValue::Float(p.translate[1]),
            PropId::ROTATION_X | PropId::ROTATION_Y | PropId::PERSPECTIVE => PropertyValue::Float(node.depth_value(property)),
            PropId::BLUR => PropertyValue::Float(p.blur),
            PropId::BACKDROP_BLUR => PropertyValue::Float(p.backdrop_blur),
            PropId::BACKDROP_SATURATION => PropertyValue::Float(p.backdrop_saturation),
            PropId::FILTER => PropertyValue::Filter(p.effects.as_ref().map(|e| e.filter.clone()).unwrap_or_default()),
            PropId::STROKE_START => PropertyValue::Float(p.trim()[0]),
            PropId::STROKE_END => PropertyValue::Float(p.trim()[1]),
            PropId::LAYOUT_POSITION => PropertyValue::Float(0.0),
            PropId::PATH => PropertyValue::Float(self.nodes.kind::<crate::vector::PathBlock>(id).and_then(|b| b.morph.as_ref()).map_or(1.0, |m| m.progress)),
            PropId::WIDTH => PropertyValue::Float(node.bounds.width),
            PropId::HEIGHT => PropertyValue::Float(node.bounds.height),
            p if p.is_spacing() => PropertyValue::Float(self.layout.spacing_px(node.layout, p)),
            // 不能做动画的属性没有退场动画（声明时已经挡掉）
            _ => PropertyValue::Float(0.0),
        }
    }

    /// 可动画属性的新值：有动画就改动画目标，没有就直接写入
    pub(crate) fn set_property(&mut self, id: NodeId, property: PropId, value: PropertyValue) {
        // 被时间线接管着：新值和接管前的一样就不用管；不一样就交还这个属性，下面从此刻的值接着过渡
        if !self.interrupt_timeline(id, property, timeline::Incoming::Value(&value)) {
            return;
        }
        // 透明度决定元素在不在无障碍树里
        if property == PropId::OPACITY {
            self.accessibility_touch_parent(id);
        }
        let Some(node) = self.nodes.get_mut(id) else { return };
        if let Some(index) = node.animations.iter().position(|slot| slot.property == property) {
            // 滤镜之间的过渡：按进度混合两端
            if let PropertyValue::Filter(target) = value {
                self.animate_filter(id, index, target);
                return;
            }
            // 渐变、几层投影、内阴影参与的过渡：按进度混合两端
            if property.mixes() && (!value.is_simple() || node.animations[index].mix.is_some()) {
                self.animate_mix(id, index, value);
                return;
            }
            let now = self.anim.now();
            let slot = &mut node.animations[index];
            let mut components = [0.0; MAX_COMPONENTS];
            let len = value.to_components(&mut components);
            match &mut slot.track {
                None => slot.track = Some(CurveTrack::new(slot.curve, &components[..len], property.tolerance())),
                // `without_animation` 或系统打开了"减少动态效果"（3D 深度属性以及带延迟的过渡直接到位、不等延迟）
                Some(track) if animations_disabled() || (is_motion_reduced() && (property.is_depth() || !slot.curve.delay().is_zero())) => {
                    // 直接跳到新值；合成层的动画让渲染线程也跳过去
                    track.jump(&components[..len]);
                    if mem::take(&mut slot.queued) {
                        self.anim.dequeue(id, index);
                    }
                    if node.layer && is_compositor(property) {
                        let track = track.clone();
                        self.commit.track(LayerTrack::new(layer_key(id), property, track));
                        // 和动画推进一样：主线程只记下当前值（命中测试用），不重建图元。
                        // 拖动时每帧直接跳到新位置的元素因此只动合成层
                        node.set_value(property, value);
                        self.paint.mark_worlds();
                        self.accessibility.touch(id);
                        return;
                    }
                }
                Some(track) => {
                    // 从此刻的位置（弹簧还有速度）改去新目标；目标没变时什么都不做
                    let retarget = track.target() != &components[..len];
                    #[cfg(feature = "inspect")]
                    let from = retarget.then(|| super::inspect::sample_now(track, now));
                    track.retarget(now, &components[..len]);
                    // 零时长和小于弹簧阈值的变化也要采样一次，把终值交给布局和命中测试。
                    if retarget {
                        if !slot.queued {
                            slot.queued = true;
                            self.anim.queue(id, index);
                        } else {
                            self.anim.mark_dirty();
                        }
                    }
                    // 合成层的变换、透明度动画：把轨道整份交给渲染线程，两边按同一个时刻采样
                    if retarget && node.layer && is_compositor(property) {
                        let track = track.clone();
                        self.commit.track(LayerTrack::new(layer_key(id), property, track));
                    }
                    #[cfg(feature = "inspect")]
                    if let Some(from) = from {
                        let track = track.clone();
                        self.note_animation(id, property, &track, now, &from);
                    }
                    return;
                }
            }
        }
        self.write(id, property, value);
    }

    /// 开发工具换一条过渡的曲线：之后的变化按新曲线走。正在动的从此刻的位置、带着此刻的速度换成新曲线，接着走向原来的目标
    /// （补间不带速度，从此刻的位置按新的时长走完），时间线上前一段算被打断、新的一段从这一刻开始
    #[cfg(feature = "inspect")]
    pub(super) fn swap_transition_curve(&mut self, id: NodeId, index: usize, curve: Curve) {
        let now = self.anim.now();
        let Some(node) = self.nodes.get_mut(id) else { return };
        let layer = node.layer;
        let Some(slot) = node.animations.get_mut(index) else { return };
        slot.curve = curve;
        let Some(track) = &slot.track else { return };
        let target = track.target().to_vec();
        let len = target.len();
        let moving = track.is_moving(now);
        let (mut current, mut velocity) = ([0.0; MAX_COMPONENTS], [0.0; MAX_COMPONENTS]);
        track.sample(now, &mut current);
        track.velocity(now, &mut velocity);
        let mut fresh = CurveTrack::new(curve, &target, slot.property.tolerance());
        if moving {
            fresh.restart(now, &current[..len], &velocity[..len]);
        }
        let property = slot.property;
        let mixed = slot.mix.is_some();
        slot.track = Some(fresh.clone());
        if !moving {
            return;
        }
        if !slot.queued {
            slot.queued = true;
            self.anim.queue(id, index);
        } else {
            self.anim.mark_dirty();
        }
        if layer && is_compositor(property) {
            let mix = match self.nodes[id].animations[index].mix.as_deref() {
                Some(Mix::Filter(mix)) => Some(mix.clone()),
                _ => None,
            };
            let track = match mix {
                Some(mix) => LayerTrack::filter(layer_key(id), fresh.clone(), mix),
                None => LayerTrack::new(layer_key(id), property, fresh.clone()),
            };
            self.commit.track(track);
        }
        // 按进度混合的（渐变、几层投影、滤镜）轨道是 0 到 1 的进度，不按值记
        if !mixed {
            self.note_animation(id, property, &fresh, now, &current[..len]);
        }
    }

    /// 开发工具给元素加一条过渡：轨道停在此刻的值上（之后的变化就按它过渡，不用等第一次给值）
    #[cfg(feature = "inspect")]
    pub(super) fn add_transition_slot(&mut self, id: NodeId, property: PropId, curve: Curve) {
        if !self.nodes.contains_key(id) {
            return;
        }
        let current = self.current_value(id, property);
        self.layout.motion(self.nodes[id].layout, property, false, true);
        let mut slot = AnimSlot::new(property, curve);
        if current.is_simple() {
            let mut components = [0.0; MAX_COMPONENTS];
            let len = current.to_components(&mut components);
            slot.track = Some(CurveTrack::new(curve, &components[..len], property.tolerance()));
        }
        self.nodes[id].animations.push(slot);
    }

    /// 宽高：像素值照常走 `set_property`（声明了动画就过渡）；百分比、auto 等直接写进样式，
    /// 并停下进行中的动画。之后再切回像素值时，从当前的布局尺寸出发过渡（auto → 像素也能平滑过渡）
    pub(super) fn set_size(&mut self, id: NodeId, property: PropId, length: Length) {
        if !matches!(length, Length::Px(_)) && !self.interrupt_timeline(id, property, timeline::Incoming::Size(length)) {
            return;
        }
        let Some(node) = self.nodes.get_mut(id) else { return };
        let height = property == PropId::HEIGHT;
        let index = node.animations.iter().position(|slot| slot.property == property);
        match (length, index) {
            (Length::Px(v), Some(index)) => {
                // 挂载后还没布局过（`bounds` 是默认值）的初始值不做动画
                let slot = &mut node.animations[index];
                if slot.track.is_none() && node.bounds != Rect::default() {
                    let current = if height { node.bounds.height } else { node.bounds.width };
                    slot.track = Some(slot.rest(&[current]));
                }
                self.set_property(id, property, PropertyValue::Float(v));
            }
            (Length::Px(v), None) => self.write(id, property, PropertyValue::Float(v)),
            (length, index) => {
                if let Some(index) = index {
                    let slot = &mut node.animations[index];
                    slot.track = None;
                    if mem::take(&mut slot.queued) {
                        self.anim.active.retain(|&entry| entry != (id, index));
                    }
                }
                self.update_style(id, |s| crate::layout::set_dimension(s, height, length));
            }
        }
    }

    pub(super) fn spacing(&self, id: NodeId, property: PropId) -> LengthPercentage {
        let s = self.layout.style(self.nodes[id].layout);
        match property {
            PropId::PADDING_LEFT => s.padding.left,
            PropId::PADDING_RIGHT => s.padding.right,
            PropId::PADDING_TOP => s.padding.top,
            PropId::PADDING_BOTTOM => s.padding.bottom,
            PropId::GAP_X => s.gap.width,
            PropId::GAP_Y => s.gap.height,
            _ => unreachable!("间距属性必须先按边或轴展开"),
        }
    }

    pub(super) fn write_spacing(&mut self, id: NodeId, property: PropId, v: LengthPercentage) {
        self.update_style(id, |s| match property {
            PropId::PADDING_LEFT => s.padding.left = v,
            PropId::PADDING_RIGHT => s.padding.right = v,
            PropId::PADDING_TOP => s.padding.top = v,
            PropId::PADDING_BOTTOM => s.padding.bottom = v,
            PropId::GAP_X => s.gap.width = v,
            PropId::GAP_Y => s.gap.height = v,
            _ => unreachable!("间距属性必须先按边或轴展开"),
        });
    }

    /// 像素值独立过渡。相对长度保留原始表达式，立即交回布局求解。
    pub(super) fn set_spacing(&mut self, id: NodeId, property: PropId, length: Length) {
        for &part in property.targets() {
            self.set_spacing_part(id, part, length);
        }
    }

    fn set_spacing_part(&mut self, id: NodeId, property: PropId, length: Length) {
        if let Length::Px(px) = length {
            let Some(node) = self.nodes.get_mut(id) else { return };
            if node.bounds != Rect::default()
                && let Some(slot) = node.animations.iter_mut().find(|s| s.property == property)
                && slot.track.is_none()
            {
                let current = self.layout.spacing_px(node.layout, property);
                slot.track = Some(slot.rest(&[current]));
            }
            return self.set_property(id, property, PropertyValue::Float(px));
        }
        if self.interrupt_timeline(id, property, timeline::Incoming::Size(length)) {
            self.set_relative_spacing(id, property, length.lp());
        }
    }

    pub(super) fn set_relative_spacing(&mut self, id: NodeId, property: PropId, value: LengthPercentage) {
        let Some(node) = self.nodes.get_mut(id) else { return };
        if let Some(index) = node.animations.iter().position(|slot| slot.property == property) {
            let slot = &mut node.animations[index];
            slot.track = None;
            if mem::take(&mut slot.queued) {
                self.anim.active.retain(|&entry| entry != (id, index));
            }
        }
        self.write_spacing(id, property, value);
    }

    /// 新值是渐变、几层投影、内阴影（或者正在和它们过渡）：从此刻的样子按进度混合到新值。
    /// 打断时把此刻的变化速度投影到新方向上，弹簧不会突然停下再出发
    pub(super) fn animate_mix(&mut self, id: NodeId, index: usize, target: PropertyValue) {
        let property = self.nodes[id].animations[index].property;
        let current = self.current_value(id, property);
        let now = self.anim.now();
        let slot = &mut self.nodes[id].animations[index];
        if slot.track.is_none() || animations_disabled() || (is_motion_reduced() && !slot.curve.delay().is_zero()) {
            // 初始值不做动画；without_animation 或减少动态效果下的延迟过渡直接跳到新值
            slot.track = Some(slot.rest(&[1.0]));
            slot.mix = Some(Box::new(Mix::new(target.clone(), target.clone())));
            if mem::take(&mut slot.queued) {
                self.anim.dequeue(id, index);
            }
            self.write(id, property, target);
            return;
        }
        if slot.mix.as_ref().is_some_and(|mix| mix.target() == target) {
            return;
        }
        // 此刻的进度和速度（按分量的动画是各分量的速度）
        let (mut value, mut rate) = ([0.0; MAX_COMPONENTS], [0.0; MAX_COMPONENTS]);
        let velocity = match (&slot.mix, &slot.track) {
            (Some(mix), Some(track)) => {
                track.sample(now, &mut value);
                track.velocity(now, &mut rate);
                mix.retarget(&current, &target, value[0], rate[0])
            }
            (None, Some(track)) => {
                track.velocity(now, &mut rate);
                Mix::retarget_components(&current, &target, &rate[..track.len()])
            }
            _ => 0.0,
        };
        // 进度从 0 带着投影过来的速度奔向 1
        let mut track = slot.rest(&[1.0]);
        track.restart(now, &[0.0], &[velocity]);
        #[cfg(feature = "inspect")]
        let noted = (track.clone(), current.clone(), target.clone());
        slot.track = Some(track);
        slot.mix = Some(Box::new(Mix::new(current, target)));
        if !slot.queued {
            slot.queued = true;
            self.anim.queue(id, index);
        } else {
            self.anim.mark_dirty();
        }
        #[cfg(feature = "inspect")]
        self.note_mix(id, property, &noted.0, now, &noted.1, &noted.2);
    }
}

/// 按进度混合的动画停稳了：值正好是目标；目标是纯色、一层外投影时回到按分量做动画
#[cold]
#[inline(never)]
fn settle_mix(slot: &mut AnimSlot) -> PropertyValue {
    let to = slot.mix.as_ref().expect("正在混合").target();
    if to.is_simple() {
        let mut components = [0.0; MAX_COMPONENTS];
        let len = to.to_components(&mut components);
        slot.track = Some(slot.rest(&components[..len]));
        slot.mix = None;
    }
    to
}

/// 等着的退场节点卸载了的：写它们的信号（树已经释放借用）。返回有没有写
pub(super) fn flush_exits(tree: &super::TreeRef) -> bool {
    let done: Vec<reactive::Signal<u64>> = {
        let mut t = tree.borrow_mut();
        if t.anim.exit_waiters.is_empty() {
            return false;
        }
        let waiters = mem::take(&mut t.anim.exit_waiters);
        let (gone, waiting): (Vec<_>, Vec<_>) = waiters.into_iter().partition(|(id, _)| !t.nodes.contains_key(*id));
        t.anim.exit_waiters = waiting;
        gone.into_iter().map(|(_, signal)| signal).collect()
    };
    if done.is_empty() {
        return false;
    }
    reactive::batch(|| {
        for signal in &done {
            signal.update(|n| *n += 1);
        }
    });
    true
}
