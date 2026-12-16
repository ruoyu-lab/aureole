//! 画布的局部更新。整份绘制时只给内置画布记一段，用户自定义的种类可以画多幅 Drawing，仍走原来的路径。
//! 修补时只有变了的画布经过排版、栅格化和坐标变换。先在复用的缓冲里核对依赖的表，全部通过后才动原列表。

use std::ops::Range;

use scene::{DisplayList, Quad, QuadEffect};

use super::canvas::CanvasArea;
use super::{NodeId, NodeStore};
use crate::canvas::CanvasKind;
use crate::image::ImageSystem;
use crate::kinds::PaintContext;
use crate::text::TextSystem;

struct Placed {
    id: NodeId,
    area: CanvasArea,
    pending: bool,
    bounds: [f32; 4],
    quads: Range<usize>,
    clips: Range<usize>,
    gradients: Range<usize>,
    /// 里面有画布画的图片（它们要自己的着色器特性）
    sprites: bool,
}

#[derive(Default)]
pub(super) struct CanvasPatches {
    /// 按绘制顺序连续登记。节点记下标，整份重建时无需重新分配或散列。
    placed: Vec<Placed>,
    outside: Vec<[f32; 4]>,
    pending: Vec<usize>,
    pending_quads: usize,
    scratch: DisplayList,
    /// 依次放进 scratch.quads 的各段的结束位置
    ends: Vec<usize>,
}

impl CanvasPatches {
    pub(super) fn clear(&mut self) {
        self.placed.clear();
        self.pending.clear();
        self.pending_quads = 0;
        self.outside.clear();
    }

    pub(super) fn record(cx: &mut PaintContext, start: [usize; 3]) -> usize {
        let [quads, clips, gradients] = start;
        let placed = Placed {
            id: cx.id,
            area: CanvasArea::new(cx),
            pending: false,
            bounds: scene::EMPTY_BOUNDS,
            quads: quads..cx.list.quads.len(),
            clips: clips..cx.list.clips.len(),
            gradients: gradients..cx.list.gradients.len(),
            sprites: cx.list.quads[quads..].iter().any(Quad::is_sprite),
        };
        let canvases = &mut cx.tree.paint.canvases;
        canvases.placed.push(placed);
        canvases.placed.len() - 1
    }

    /// 只在有分组时调用。整份生成时分别算各画布和其余图元的范围。局部更新时画布的范围在 write
    /// 里更新，只有普通形状的外接矩形也变了才重新扫画布以外的部分。拖放影子中重复出现的画布按各次绘制分别算。
    pub(super) fn layer_bounds(&mut self, list: &mut DisplayList, moved: bool) {
        let rebuild = self.outside.is_empty();
        let layers = &mut list.layer_bounds;
        if self.placed.is_empty() {
            layers.fill(scene::EMPTY_BOUNDS);
            include_quads(layers, &list.quads);
            return;
        }
        if rebuild || moved {
            self.outside.clear();
            self.outside.resize(layers.len(), scene::EMPTY_BOUNDS);
            let mut first = 0;
            for p in &mut self.placed {
                include_quads(&mut self.outside, &list.quads[first..p.quads.start]);
                if rebuild {
                    p.bounds = bounds(&list.quads[p.quads.clone()]);
                }
                first = p.quads.end;
            }
            include_quads(&mut self.outside, &list.quads[first..]);
        }
        layers.copy_from_slice(&self.outside);
        for p in &self.placed {
            let layer = &mut layers[p.area.layer as usize];
            *layer = union(*layer, p.bounds);
        }
    }

    pub(super) fn request(&mut self, id: NodeId, index: usize, total: usize) -> bool {
        let Some(p) = self.placed.get_mut(index).filter(|p| p.id == id) else { return false };
        if !p.pending {
            self.pending.push(index);
            self.pending_quads += p.quads.len();
            p.pending = true;
        }
        // 全部画布一起更新且覆盖整份列表时，直接遍历。省掉试补和遍历画布表的开销。
        self.pending.len() != self.placed.len() || self.pending_quads != total
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// 返回图元总数是否变化。只允许平面列表末尾的最后一块画布增减图元，保证不移动后续下标，
    /// 不改变分组、遮罩、特效和合成层。长度改变时宿主仍会收到一份完整的场景。
    pub(super) fn prepare(&mut self, nodes: &mut NodeStore, text: &mut TextSystem, images: &mut ImageSystem, list: &DisplayList, flat: bool, folded: &[u32]) -> Option<bool> {
        let mut resized = false;
        let scratch = &mut self.scratch;
        scratch.quads.clear();
        self.ends.clear();
        for &index in &self.pending {
            let p = &self.placed[index];
            if folded.iter().any(|&q| p.quads.contains(&(q as usize))) {
                return None;
            }
            let canvas = nodes.kind_mut::<CanvasKind>(p.id)?;
            // 新用到的图片还没有位置：完整遍历之前统一装箱
            canvas.drawing.hold_images(images);
            if canvas.drawing.recording.as_ref().is_some_and(|rec| rec.images.iter().any(|image| !images.is_settled(image))) {
                return None;
            }
            let start = scratch.quads.len();
            scratch.clips.clear();
            scratch.gradients.clear();
            scratch.quad_effects.clear();
            scratch.extended = false;
            // 局部的 0 号裁剪保留到核对时再接上祖先。继承的文字渐变已经是全局下标。
            canvas.drawing.paint_into(text, images, CanvasArea { clip: 0, ..p.area }, scratch);
            if text.atlas_full() || (scratch.extended && !list.extended) || !p.same_textures(scratch, start, list) || !p.rebase(scratch, start, list) {
                return None;
            }
            let new = &scratch.quads[start..];
            if new.len() != p.quads.len() {
                if !flat || p.quads.end != list.quads.len() || index + 1 != self.placed.len() {
                    return None;
                }
                resized = true;
            } else if !p.compatible(new, list) {
                return None;
            }
            self.ends.push(scratch.quads.len());
        }
        Some(resized)
    }

    pub(super) fn write(&mut self, list: &mut DisplayList, touched: &mut Vec<Range<u32>>) {
        let mut first = 0;
        self.pending_quads = 0;
        for (index, end) in self.pending.drain(..).zip(self.ends.drain(..)) {
            let p = &mut self.placed[index];
            p.pending = false;
            let new = &self.scratch.quads[first..end];
            if !list.groups.is_empty() {
                p.bounds = bounds(new);
            }
            if new.len() == p.quads.len() {
                list.quads[p.quads.clone()].copy_from_slice(new);
            } else {
                list.quads.truncate(p.quads.start);
                list.quads.extend_from_slice(new);
                p.quads.end = list.quads.len();
            }
            if !new.is_empty() {
                touched.push(p.quads.start as u32..p.quads.end as u32);
            }
            first = end;
        }
    }
}

impl Placed {
    /// 单独纹理的图片逐个对得上（同一个位置、同一张纹理）：特效表不用动，渲染器排好的绘制步骤也不变
    fn same_textures(&self, scratch: &DisplayList, first: usize, list: &DisplayList) -> bool {
        let from = list.quad_effects.partition_point(|e| (e.quad() as usize) < self.quads.start);
        let old = list.quad_effects[from..].iter().take_while(|e| (e.quad() as usize) < self.quads.end);
        let place = |e: &QuadEffect, start: usize| match *e {
            QuadEffect::Image { quad, texture } => Some((quad as usize - start, texture)),
            _ => None,
        };
        old.map(|e| place(e, self.quads.start)).eq(scratch.quad_effects.iter().map(|e| place(e, first)))
    }

    /// 图元引用的裁剪、渐变必须仍能用原来的表。局部编号从 1 开始，换回整份列表的编号后逐项核对。
    fn rebase(&self, scratch: &mut DisplayList, first: usize, list: &DisplayList) -> bool {
        let clip = |i| if i == 0 { self.area.clip } else { self.clips.start as u32 + i };
        for c in &mut scratch.clips {
            c.parent = clip(c.parent);
        }
        if scratch.clips != list.clips[self.clips.clone()] {
            return false;
        }
        // 整张渐变表只有一个 0 号占位。混用继承的渐变和画布自己的渐变时，局部编号有歧义，交给完整遍历。
        let base = self.gradients.start.saturating_sub(1);
        let skip = usize::from(self.gradients.start != 0 && !scratch.gradients.is_empty());
        if scratch.gradients[skip..] != list.gradients[self.gradients.clone()] || (self.area.ink.gradient != 0 && !scratch.gradients.is_empty()) {
            return false;
        }
        let remap_clip = self.area.clip != 0 || (!self.clips.is_empty() && self.clips.start != 0);
        let remap_gradient = base != 0 && !scratch.gradients.is_empty();
        if remap_clip || remap_gradient {
            for q in &mut scratch.quads[first..] {
                q.clip = clip(q.clip);
                if remap_gradient {
                    if q.gradient != 0 {
                        q.gradient += base as u32;
                    }
                    if q.border_gradient() != 0 {
                        *q = q.with_border_gradient(q.border_gradient() + base as u32);
                    }
                }
            }
        }
        true
    }

    /// 渲染器复用着色器特性区间和分组的渐变标记。没有内部裁剪、渐变和图片的画布只产生普通形状、
    /// 路径和字形，都用同一个外部裁剪，无需逐个读回旧图元。其他画布要核对各个位置的引用。
    fn compatible(&self, new: &[Quad], list: &DisplayList) -> bool {
        let sprites = self.sprites || new.iter().any(Quad::is_sprite);
        if self.clips.is_empty() && self.gradients.is_empty() && self.area.ink.gradient == 0 && !sprites {
            return true;
        }
        list.quads[self.quads.clone()].iter().zip(new).all(|(a, b)| {
            a.is_sprite() == b.is_sprite() && a.gradient == b.gradient && a.border_gradient() == b.border_gradient()
                && (a.clip == b.clip || list.clip_features(a.clip) == list.clip_features(b.clip))
        })
    }
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn bounds(quads: &[Quad]) -> [f32; 4] {
    quads.iter().fold(scene::EMPTY_BOUNDS, |b, q| union(b, q.bounds()))
}

fn include_quads(layers: &mut [[f32; 4]], quads: &[Quad]) {
    for quad in quads {
        let layer = &mut layers[quad.layer as usize];
        *layer = union(*layer, quad.bounds());
    }
}
