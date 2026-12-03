//! 高亮和点选：开发工具指认元素时在应用的窗口里画框和小标签（不是元素：不参加布局和命中测试，也不出现在元素树里，
//! 画在显示列表的最后，盖在所有元素和浮层上面）。工具说画哪几个框（[`Highlights`]），这里每次绘制按元素此刻的
//! 位置画，标签里的大小也是此刻的。
//!
//! 每个框挂在它的元素所在的合成层上（自己单独成层的就是自己那一层，不然是最近的单独成层的祖先，都没有是根层），
//! 坐标是层内的：元素在渲染线程上平移、缩放、旋转、滚动时框跟着它的层走，不用主线程重画，看合成层、重画时
//! 开发工具自己不添乱。标签一般和框同一层（只跟着平移）；那一层在转、在缩放、是 3D 的时，标签挂到外面一层、
//! 放在它的布局位置上，不跟着转、跟着缩。
//!
//! - 选中的：内边距的一圈和实线的框
//! - 指着的：浅色的底和框
//! - 提醒的：红色的框（例如这一帧重新布局了的元素）
//! - 布局的一部分（工具里指着内外边距、间距、宽高这些属性时）：外边距橙色、内边距绿色（只画指着的那几边），
//!   子元素之间的间距紫色（子元素各一圈淡紫的框），内容蓝色
//! - 轮廓：每个看得见的元素一个淡色的框，够大的左上角写着种类
//! - 重画的地方闪一下：只补了几块图元的元素绿色，整份重建时整个窗口一圈红、引起它的元素标红，一会儿就消失
//!   （闪的框是开发工具画的，画它引起的重建不算原因，也不再闪）
//! - 合成层：单独成层的元素一个橙色的框，标签写着为什么成层；滚动的内容框它的视口（内容的层铺满整个内容）
//!
//! 点选时的命中只看看得见的：有没有处理器、是不是禁用都不管，浮层在上面。

use std::collections::HashMap;

use scene::{Color, DisplayList, Quad};

use super::{Tree, node_id};
use crate::compositor::LayerInfo;
use crate::geometry::Transform;
use crate::property::PropId;
use crate::tree::depth::parent_eye;
use crate::tree::node::layer_key;
use crate::geometry::{Affine, Rect};
use crate::text::{Ink, TextBlock, TextStyle};
use crate::tree::NodeId;

/// 框和标签的颜色
const MARK: Color = Color::rgba(47, 107, 255, 1.0);
const MARK_FILL: Color = Color::rgba(47, 107, 255, 0.12);
const OUTLINE: Color = Color::rgba(47, 107, 255, 0.38);
const OUTLINE_TAG: Color = Color::rgba(47, 107, 255, 0.78);
const WARN: Color = Color::rgba(229, 72, 77, 1.0);
const WARN_FILL: Color = Color::rgba(229, 72, 77, 0.09);
const PADDING: Color = Color::rgba(92, 190, 120, 0.34);
const MARGIN: Color = Color::rgba(246, 166, 90, 0.42);
const GAP: Color = Color::rgba(160, 92, 230, 0.30);
const GAP_LINE: Color = Color::rgba(160, 92, 230, 0.75);
const CONTENT: Color = Color::rgba(93, 151, 230, 0.36);
const LAYOUT_LINE: Color = Color::rgba(47, 107, 255, 0.55);
const PATCH_FLASH: Color = Color::rgba(48, 164, 108, 0.38);
const REBUILD_FLASH: Color = Color::rgba(229, 72, 77, 0.24);
const LAYER: Color = Color::rgba(232, 145, 45, 1.0);
/// 右上角"模拟中"的底色
const BANNER: Color = Color::rgba(196, 110, 20, 0.92);
const TAG_TEXT: Color = Color::rgba(255, 255, 255, 1.0);

/// 标签的字号、高、左右留白
const TAG_SIZE: f32 = 11.5;
const TAG_HEIGHT: f32 = 18.0;
const TAG_PAD: f32 = 6.0;
/// 轮廓左上角种类名的字号、高
const KIND_SIZE: f32 = 10.0;
const KIND_HEIGHT: f32 = 14.0;
/// 元素至少这么大才在轮廓上写种类
const KIND_MIN: [f32; 2] = [60.0, 18.0];
/// 闪一下留多久（秒）
const FLASH: f64 = 0.45;
/// 同时最多闪几个元素、画几个合成层的框
const MAX_FLASHES: usize = 64;
const MAX_LAYERS: usize = 200;
/// 合成层不多于这么多个时每个都写标签，多了只给够大的写
const LAYER_TAGS: usize = 24;

/// 一个框的样子
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HighlightStyle {
    /// 选中的：内边距的一圈和实线的框
    Selected,
    /// 指着的：浅色的底和框
    Hovered,
    /// 提醒：红色的框
    Warning,
    /// 布局的一部分：外边距、内边距、间距、内容（指着这些属性时画），`sides` 是哪几边、哪个方向
    Layout {
        /// 哪一部分
        part: LayoutPart,
        /// 哪几边（外边距、内边距）或者哪个方向的间距
        sides: Sides,
    },
}

/// 布局的一部分
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutPart {
    /// 外边距：边框外面橙色的一圈
    Margin,
    /// 内边距：边框以内、内容以外绿色的一圈
    Padding,
    /// 子元素之间的间距：空出来的地方紫色，子元素各一圈淡紫的框
    Gap,
    /// 内容：去掉边框、内边距的那一块，蓝色
    Content,
}

/// 外边距、内边距的哪几边，间距的哪个方向（可以合起来：`Sides::LEFT | Sides::RIGHT`）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sides(pub u8);

impl Sides {
    /// 上边
    pub const TOP: Self = Self(1);
    /// 右边
    pub const RIGHT: Self = Self(1 << 1);
    /// 下边
    pub const BOTTOM: Self = Self(1 << 2);
    /// 左边
    pub const LEFT: Self = Self(1 << 3);
    /// 四边
    pub const ALL: Self = Self(0b1111);
    /// 间距：左右挨着的之间（`gap_x`）
    pub const COLUMNS: Self = Self(1 << 4);
    /// 间距：上下挨着的之间（`gap_y`）
    pub const ROWS: Self = Self(1 << 5);

    /// 有 `other` 里的全部
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Sides {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// 框旁边的小标签：`标题  宽 × 高  说明`，没有的部分不写
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HighlightTag {
    /// 开头的一段（元素的种类和名字）
    pub title: String,
    /// 写上此刻的大小
    pub size: bool,
    /// 最后一段（代码的位置、提醒的话）
    pub note: String,
}

/// 一个框
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightBox {
    /// 元素的编号
    pub node: u64,
    /// 样子
    pub style: HighlightStyle,
    /// 标签；`None` 不画
    pub tag: Option<HighlightTag>,
}

/// 应用的窗口里画的：几个框，和要不要画每个元素的轮廓、重画的地方、合成层。默认什么都不画
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Highlights {
    /// 框，后面的盖在前面的上面
    pub boxes: Vec<HighlightBox>,
    /// 画出每个看得见的元素的轮廓
    pub outlines: bool,
    /// 重画的地方闪一下
    pub repaints: bool,
    /// 画出合成层和为什么成层
    pub layers: bool,
    /// 窗口右上角的一条提醒（开发工具在模拟慢的机器时写"模拟中"）
    pub banner: Option<String>,
}

impl Highlights {
    /// 什么都不画
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty() && !self.outlines && !self.repaints && !self.layers && self.banner.is_none()
    }
}

/// 闪着的一处：元素（`None` 是整个窗口的一圈）、是不是整份重建、到什么时候（宿主时刻）
#[derive(Clone, Copy, PartialEq)]
struct Flash {
    node: Option<NodeId>,
    rebuilt: bool,
    until: f64,
}

/// 一个框挂在哪：层号（显示列表里的，0 是根层）和在那一层里的位置（层内的坐标）
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placed {
    layer: u32,
    rect: Rect,
}

/// 层表里每个元素的层号（按 `layer_key`）
type LayerIndex = HashMap<u64, (u32, NodeId)>;

#[derive(Default)]
pub(super) struct Painter {
    wanted: Highlights,
    /// 上次画在哪（层号和层内的位置）：布局变了、元素卸载了时要重画；元素在渲染线程上动时框跟着它的层走，不用重画
    painted: Vec<Placed>,
    /// 标签的文字：一个框一个，轮廓的种类名按名字留着，合成层的按原因留着
    tags: Vec<TextBlock>,
    kinds: HashMap<&'static str, TextBlock>,
    layer_tags: HashMap<String, TextBlock>,
    /// 右上角那一条提醒的字
    banner: TextBlock,
    /// 闪着的
    flashes: Vec<Flash>,
    /// 有新闪的：一帧结束时重画
    flashed: bool,
}

impl Painter {
    /// 工具要重画的地方闪一下
    pub(super) fn wants_flashes(&self) -> bool {
        self.wanted.repaints
    }

    /// 这些元素重画了（元素、是不是它引起了整份重建；`rebuilt` 是这一次整份重建了）：闪到 `now` 之后一会儿。
    /// 已经在闪的只延长（不用重画：一直在补的元素闪着时不因为画框每帧整份重建）
    pub(super) fn flash(&mut self, nodes: &[(NodeId, bool)], rebuilt: bool, now: f64) {
        let until = now + FLASH;
        let all = nodes.iter().map(|&(id, r)| (Some(id), r)).chain(rebuilt.then_some((None, true)));
        for (node, rebuilt) in all {
            if let Some(f) = self.flashes.iter_mut().find(|f| f.node == node) {
                self.flashed |= rebuilt && !f.rebuilt;
                f.rebuilt |= rebuilt;
                f.until = until;
            } else if self.flashes.len() < MAX_FLASHES {
                self.flashes.push(Flash { node, rebuilt, until });
                self.flashed = true;
            }
        }
    }
}

/// 会让标签跟着转、跟着缩放的属性：层在动这些时标签不挂在这一层上
const TWISTS: [PropId; 5] = [PropId::SCALE, PropId::ROTATION, PropId::ROTATION_X, PropId::ROTATION_Y, PropId::PERSPECTIVE];

/// 画完一批框以后把它们挂到 `layer` 上（层内的坐标，渲染线程按层此刻的变换画）
fn hang(list: &mut DisplayList, from: usize, layer: u32) {
    for quad in &mut list.quads[from..] {
        quad.layer = layer;
    }
}

impl Tree {
    pub(super) fn set_highlights(&mut self, mut wanted: Highlights) {
        wanted.boxes.retain(|b| self.nodes.contains_key(node_id(b.node)));
        let painter = &mut self.inspector.highlight;
        if painter.wanted != wanted {
            if !wanted.repaints {
                painter.flashes.clear();
            }
            painter.wanted = wanted;
            painter.painted.clear();
            self.paint.invalidate_by(None, crate::tree::paint::PaintWhy::Inspector);
            self.refresh_noting();
        }
    }

    /// 一遍帧开始（`now` 是宿主时刻）：有新闪的、闪完了的（元素卸载了的）要重画
    pub(in crate::tree) fn refresh_flashes(&mut self, now: f64) {
        let nodes = &self.nodes;
        let painter = &mut self.inspector.highlight;
        if painter.flashes.is_empty() {
            return;
        }
        let before = painter.flashes.len();
        painter.flashes.retain(|f| f.until > now && f.node.is_none_or(|id| nodes.contains_key(id)));
        if std::mem::take(&mut painter.flashed) || painter.flashes.len() != before {
            self.paint.invalidate_by(None, crate::tree::paint::PaintWhy::Inspector);
        }
    }

    /// 闪着的要什么时候的帧：有新闪的马上要，不然在最早闪完的时刻要一帧（宿主时刻）
    pub(in crate::tree) fn flash_frame(&self) -> Option<crate::kinds::NextFrame> {
        let painter = &self.inspector.highlight;
        if painter.flashed {
            return Some(crate::kinds::NextFrame::Continuous);
        }
        let end = painter.flashes.iter().map(|f| f.until).min_by(f64::total_cmp)?;
        Some(crate::kinds::NextFrame::At(std::time::Duration::from_secs_f64(end.max(0.0))))
    }

    /// 布局变了、框着的元素卸载了时重画（一帧结束时调用）。元素在合成层上动（滚动、变换、透明度的动画）不用重画：
    /// 框挂在它的层上，渲染线程带着走
    pub(super) fn refresh_highlights(&mut self) {
        if self.inspector.highlight.wanted.is_empty() {
            return;
        }
        let nodes = &self.nodes;
        let painter = &mut self.inspector.highlight;
        let before = painter.wanted.boxes.len();
        painter.wanted.boxes.retain(|b| nodes.contains_key(node_id(b.node)));
        let gone = painter.wanted.boxes.len() != before;
        let index = layer_index(&self.paint.layers()[..]);
        if gone || self.highlight_places(&index) != self.inspector.highlight.painted {
            self.paint.invalidate_by(None, crate::tree::paint::PaintWhy::Inspector);
        }
    }

    /// 要画的框挂在哪（轮廓的在前，合成层的、闪的、框的在后），和画的时候算的一样
    fn highlight_places(&self, index: &LayerIndex) -> Vec<Placed> {
        let wanted = &self.inspector.highlight.wanted;
        let mut places: Vec<Placed> = Vec::new();
        if wanted.outlines {
            places.extend(self.visible_nodes().into_iter().filter_map(|id| self.placed(id, index)));
        }
        if wanted.layers {
            places.extend(self.layer_nodes().into_iter().filter_map(|(_, framed)| self.placed(framed, index)));
        }
        places.extend(self.inspector.highlight.flashes.iter().filter_map(|f| f.node.and_then(|id| self.placed(id, index))));
        places.extend(wanted.boxes.iter().filter_map(|b| self.placed(node_id(b.node), index)));
        places
    }

    /// 元素挂在哪一层：自己或最近的祖先单独成层的那一个（层号和那个元素）；都没有是根层
    fn layer_of(&self, id: NodeId, index: &LayerIndex) -> (u32, Option<NodeId>) {
        let mut current = Some(id);
        while let Some(n) = current {
            if let Some(&(layer, node)) = index.get(&layer_key(n)) {
                return (layer, Some(node));
            }
            current = self.nodes.get(n).and_then(|node| node.parent);
        }
        (0, None)
    }

    /// `id` 在 `top` 那一层（单独成层的元素，`None` 是根层）的坐标里的位置：从它（`own` 为假时从它的父元素）
    /// 往上到那一层之间各个元素的变换，套在它的布局位置上。层自己的变换不算（渲染线程加上）
    fn rect_in(&self, id: NodeId, top: Option<NodeId>, own: bool) -> Option<Rect> {
        let node = self.nodes.get(id)?;
        let mut chain = Vec::new();
        let mut current = if own { Some(id) } else { node.parent };
        while let Some(n) = current.filter(|&n| Some(n) != top) {
            chain.push(n);
            current = self.nodes.get(n)?.parent;
        }
        let mut world = Transform::IDENTITY;
        for &n in chain.iter().rev() {
            let node = &self.nodes[n];
            world = node.place(&world, node.bounds, parent_eye(&self.nodes, node), true);
        }
        let b = node.bounds;
        let corners = [[b.x, b.y], [b.x + b.width, b.y], [b.x, b.y + b.height], [b.x + b.width, b.y + b.height]];
        let [x0, y0, x1, y1] = corners
            .iter()
            .filter_map(|&c| world.project(c))
            .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |r, [x, y]| [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)]);
        (x0 <= x1).then_some(Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 })
    }

    /// 框挂在元素所在的层上：层号和层内的位置
    fn placed(&self, id: NodeId, index: &LayerIndex) -> Option<Placed> {
        let (layer, top) = self.layer_of(id, index);
        Some(Placed { layer, rect: self.rect_in(id, top, true)? })
    }

    /// 标签挂在哪：一般和框挂在同一层，只跟着平移；那一层在转、在缩放（或者是 3D 的）时标签跟着它转、缩放不好认，
    /// 挂到它外面一层，放在它的布局位置上
    fn tag_place(&self, id: NodeId, index: &LayerIndex) -> Option<Placed> {
        let (layer, top) = self.layer_of(id, index);
        let Some(owner) = top.filter(|&n| self.twists(n)) else { return Some(Placed { layer, rect: self.rect_in(id, top, true)? }) };
        let parent = self.nodes.get(owner)?.parent;
        let (outer, outer_top) = parent.map_or((0, None), |p| self.layer_of(p, index));
        // 元素就是那一层：不算它自己的变换；在那一层里面：先放到那一层的布局位置上
        let rect = self.rect_in(owner, outer_top, false)?;
        let inner = if id == owner { rect } else { self.rect_in(id, top, true).map_or(rect, |r| Rect { x: rect.x + r.x - self.nodes[owner].bounds.x, y: rect.y + r.y - self.nodes[owner].bounds.y, ..r }) };
        Some(Placed { layer: outer, rect: inner })
    }

    /// 单独成层的元素在转、在缩放、是 3D 的（声明了这些动画，或者时间线在动它们）
    fn twists(&self, id: NodeId) -> bool {
        let Some(node) = self.nodes.get(id) else { return false };
        node.extra.as_deref().is_some_and(super::super::depth::NodeExtra::needs_layer)
            || node.animations.iter().any(|slot| TWISTS.contains(&slot.property))
            || (node.motion & crate::tree::timeline::TAKEN != 0 && TWISTS.iter().any(|&p| self.motion.is_taken(id, p)))
    }

    /// 合成层的框：看得见的单独成层的元素，和框画在哪个元素上——一般是它自己；滚动的内容框它的视口
    /// （内容的层铺满整个内容，滚动时框会跑到视口外面）
    fn layer_nodes(&self) -> Vec<(NodeId, NodeId)> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.nodes.roots().iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(id) else { continue };
            if node.paint.opacity <= 0.0 && !node.layer {
                continue;
            }
            if out.len() < MAX_LAYERS && node.bounds.width >= 1.0 && node.bounds.height >= 1.0 && self.layer_reason(id).is_some() {
                let framed = if node.scrolled { self.viewport_of(id).unwrap_or(id) } else { id };
                out.push((id, framed));
            }
            stack.extend(node.children.iter().rev().copied());
        }
        out
    }

    /// 看得见的元素（不透明度大于 0、有大小），按画的顺序
    fn visible_nodes(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.nodes.roots().iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(id) else { continue };
            if node.paint.opacity <= 0.0 {
                continue;
            }
            if node.bounds.width >= 1.0 && node.bounds.height >= 1.0 {
                out.push(id);
            }
            stack.extend(node.children.iter().rev().copied());
        }
        out
    }

    /// 点 `at`（窗口坐标）下最深的看得见的元素
    pub(super) fn inspect_hit(&self, at: [f32; 2]) -> Option<NodeId> {
        let overlays: Vec<NodeId> = self.overlays.hosts().collect();
        // 浮层的宿主铺满窗口：点到它自己、点到它铺满的那一层不算点到浮层
        for &host in overlays.iter().rev() {
            let filler = self.nodes.get(host).and_then(|n| n.children.first().copied());
            if let Some(hit) = self.inspect_hit_under(host, at).filter(|&hit| hit != host && Some(hit) != filler) {
                return Some(hit);
            }
        }
        self.nodes.roots().iter().rev().find_map(|&root| self.inspect_hit_under(root, at))
    }

    fn inspect_hit_under(&self, id: NodeId, at: [f32; 2]) -> Option<NodeId> {
        let node = self.nodes.get(id)?;
        if node.paint.opacity <= 0.0 {
            return None;
        }
        let rect = self.screen_rect(id)?;
        let inside = rect.contains(at);
        if node.paint.clip && !inside {
            return None;
        }
        node.children.iter().rev().find_map(|&child| self.inspect_hit_under(child, at)).or(inside.then_some(id))
    }

    /// 生成显示列表的最后：画框和标签。每个框挂在它的元素所在的层上（`layers` 是这一份的层表），坐标是层内的，
    /// 元素在渲染线程上平移、缩放、旋转、滚动时框跟着走，不用主线程重画
    pub(in crate::tree) fn paint_inspector_highlight(&mut self, list: &mut DisplayList, layers: &[LayerInfo]) {
        if self.inspector.highlight.wanted.is_empty() {
            return;
        }
        let index = layer_index(layers);
        // 文字要用元素树的排版，画的时候先把画的状态拿出来
        let mut painter = std::mem::take(&mut self.inspector.highlight);
        let viewport = self.viewport();
        let mut painted = Vec::new();
        if painter.wanted.outlines {
            for id in self.visible_nodes() {
                let Some(place) = self.placed(id, &index) else { continue };
                painted.push(place);
                let rect = place.rect;
                let from = list.quads.len();
                list.quads.push(Quad::new(rect.x, rect.y, rect.width, rect.height).fill(Color::TRANSPARENT).border(1.0, OUTLINE));
                hang(list, from, place.layer);
                if rect.width > KIND_MIN[0] && rect.height > KIND_MIN[1] {
                    let kind = self.outline_kind(id);
                    let block = painter.kinds.entry(kind).or_insert_with(|| TextBlock::with_content(kind.to_owned()));
                    let from = list.quads.len();
                    self.paint_tag(list, block, kind, KIND_SIZE, KIND_HEIGHT, 4.0, [rect.x, rect.y], OUTLINE_TAG, None);
                    hang(list, from, place.layer);
                }
            }
        }
        if painter.wanted.layers {
            let nodes = self.layer_nodes();
            let tag_all = nodes.len() <= LAYER_TAGS;
            for &(id, framed) in &nodes {
                let Some(place) = self.placed(framed, &index) else { continue };
                painted.push(place);
                let rect = place.rect;
                let from = list.quads.len();
                list.quads.push(Quad::new(rect.x, rect.y, rect.width, rect.height).fill(Color::TRANSPARENT).border(1.5, LAYER));
                hang(list, from, place.layer);
                if tag_all || (rect.width > KIND_MIN[0] && rect.height > KIND_MIN[1]) {
                    let (Some(reason), Some(tag)) = (self.layer_reason(id), self.tag_place(framed, &index)) else { continue };
                    let text = format!("合成层 · {reason}");
                    let r = tag.rect;
                    let y = if r.y - KIND_HEIGHT - 2.0 >= 2.0 { r.y - KIND_HEIGHT - 2.0 } else { r.y };
                    let block = painter.layer_tags.entry(text.clone()).or_default();
                    let from = list.quads.len();
                    self.paint_tag(list, block, &text, KIND_SIZE, KIND_HEIGHT, 4.0, [r.x, y], LAYER, self.tag_clamp(framed, r, viewport));
                    hang(list, from, tag.layer);
                }
            }
        }
        for flash in painter.flashes.clone() {
            match flash.node {
                Some(id) => {
                    let Some(place) = self.placed(id, &index) else { continue };
                    painted.push(place);
                    let rect = place.rect;
                    let quad = Quad::new(rect.x, rect.y, rect.width, rect.height);
                    let from = list.quads.len();
                    list.quads.push(if flash.rebuilt { quad.fill(REBUILD_FLASH).border(1.5, WARN) } else { quad.fill(PATCH_FLASH) });
                    hang(list, from, place.layer);
                }
                None => {
                    let whole = Rect { x: 0.0, y: 0.0, width: viewport[0], height: viewport[1] };
                    let inner = Rect { x: 3.0, y: 3.0, width: (viewport[0] - 6.0).max(0.0), height: (viewport[1] - 6.0).max(0.0) };
                    ring(list, whole, inner, WARN);
                }
            }
        }
        let boxes = painter.wanted.boxes.clone();
        if painter.tags.len() < boxes.len() {
            painter.tags.resize_with(boxes.len(), TextBlock::default);
        }
        // 先画框再画标签：标签不被后面的框盖住
        let mut tags = Vec::new();
        for (i, b) in boxes.iter().enumerate() {
            let id = node_id(b.node);
            let Some(place) = self.placed(id, &index) else { continue };
            painted.push(place);
            let rect = place.rect;
            let from = list.quads.len();
            let color = match b.style {
                HighlightStyle::Selected => {
                    self.paint_padding(list, id, rect);
                    list.quads.push(Quad::new(rect.x, rect.y, rect.width, rect.height).fill(Color::TRANSPARENT).border(1.5, MARK));
                    MARK
                }
                HighlightStyle::Hovered => {
                    list.quads.push(Quad::new(rect.x, rect.y, rect.width, rect.height).fill(MARK_FILL).border(1.5, MARK));
                    MARK
                }
                HighlightStyle::Warning => {
                    list.quads.push(Quad::new(rect.x, rect.y, rect.width, rect.height).fill(WARN_FILL).border(1.5, WARN));
                    WARN
                }
                HighlightStyle::Layout { part, sides } => self.paint_layout_part(list, id, place, part, sides, &index),
            };
            hang(list, from, place.layer);
            if let Some(tag) = &b.tag {
                tags.push((i, id, tag_text(tag, rect), color));
            }
        }
        for (i, id, text, color) in tags {
            let Some(place) = self.tag_place(id, &index) else { continue };
            let rect = place.rect;
            // 放上面还是下面按它此刻在屏幕上的位置定（层在动时也不跑出窗口）
            let screen = self.screen_rect(id).unwrap_or(rect);
            let (dx, dy) = (rect.x - screen.x, rect.y - screen.y);
            let above = screen.y - TAG_HEIGHT - 4.0;
            let below = screen.y + screen.height + 4.0;
            let y = if above >= 2.0 {
                above
            } else if below + TAG_HEIGHT <= viewport[1] - 2.0 {
                below
            } else {
                screen.y + 4.0
            };
            let from = list.quads.len();
            self.paint_tag(list, &mut painter.tags[i], &text, TAG_SIZE, TAG_HEIGHT, TAG_PAD, [rect.x, y + dy], color, Some((viewport[0], dx)));
            hang(list, from, place.layer);
        }
        // 右上角的提醒：挂在根层上，不跟着谁动
        if let Some(text) = painter.wanted.banner.clone() {
            let mut block = std::mem::take(&mut painter.banner);
            self.paint_tag(list, &mut block, &text, TAG_SIZE, TAG_HEIGHT, TAG_PAD, [viewport[0], 6.0], BANNER, Some((viewport[0] - 2.0, 0.0)));
            painter.banner = block;
        }
        painter.painted = painted;
        self.inspector.highlight = painter;
    }

    /// 合成层的标签别超出窗口右边：按元素此刻在屏幕上的位置算（窗口宽，层内和屏幕上横着差多少）
    fn tag_clamp(&self, id: NodeId, rect: Rect, viewport: [f32; 2]) -> Option<(f32, f32)> {
        let screen = self.screen_rect(id)?;
        Some((viewport[0], rect.x - screen.x))
    }

    /// 选中的元素：内边距的一圈（含边框以内、内容以外）
    fn paint_padding(&self, list: &mut DisplayList, id: NodeId, b: Rect) {
        let Some(node) = self.nodes.get(id) else { return };
        let Some(layout) = self.layout.try_get(node.layout) else { return };
        let (padding, border) = (layout.padding, layout.border);
        if padding.left + padding.right + padding.top + padding.bottom <= 0.0 {
            return;
        }
        let outer = Rect { x: b.x + border.left, y: b.y + border.top, width: (b.width - border.left - border.right).max(0.0), height: (b.height - border.top - border.bottom).max(0.0) };
        let inner = Rect {
            x: outer.x + padding.left,
            y: outer.y + padding.top,
            width: (outer.width - padding.left - padding.right).max(0.0),
            height: (outer.height - padding.top - padding.bottom).max(0.0),
        };
        ring(list, outer, inner, PADDING);
    }

    /// 布局的一部分（[`HighlightStyle::Layout`]），返回标签的颜色。元素自己的框画一圈细线
    fn paint_layout_part(&self, list: &mut DisplayList, id: NodeId, place: Placed, part: LayoutPart, sides: Sides, index: &LayerIndex) -> Color {
        let b = place.rect;
        let outline = |list: &mut DisplayList, r: Rect, color: Color| list.quads.push(Quad::new(r.x, r.y, r.width, r.height).fill(Color::TRANSPARENT).border(1.0, color));
        let Some(layout) = self.nodes.get(id).and_then(|n| self.layout.try_get(n.layout)) else { return MARK };
        let (padding, border, margin) = (layout.padding, layout.border, layout.margin);
        let inset = |r: Rect, t: f32, rt: f32, bt: f32, l: f32| Rect { x: r.x + l, y: r.y + t, width: (r.width - l - rt).max(0.0), height: (r.height - t - bt).max(0.0) };
        let inside_border = inset(b, border.top, border.right, border.bottom, border.left);
        let content = inset(inside_border, padding.top, padding.right, padding.bottom, padding.left);
        match part {
            LayoutPart::Margin => {
                let outer = Rect { x: b.x - margin.left, y: b.y - margin.top, width: b.width + margin.left + margin.right, height: b.height + margin.top + margin.bottom };
                edges(list, outer, b, sides, MARGIN);
                outline(list, b, LAYOUT_LINE);
                Color::rgba(214, 126, 40, 1.0)
            }
            LayoutPart::Padding => {
                edges(list, inside_border, content, sides, PADDING);
                outline(list, b, LAYOUT_LINE);
                Color::rgba(52, 150, 84, 1.0)
            }
            LayoutPart::Content => {
                list.quads.push(Quad::new(content.x, content.y, content.width, content.height).fill(CONTENT));
                outline(list, b, LAYOUT_LINE);
                MARK
            }
            LayoutPart::Gap => {
                outline(list, b, GAP_LINE);
                // 子元素按框所在的那一层量
                let top = self.layer_of(id, index).1;
                let children: Vec<Rect> = self.nodes.get(id).map(|n| n.children.clone()).unwrap_or_default().into_iter().filter_map(|c| self.rect_in(c, top, true)).filter(|r| r.width >= 1.0 && r.height >= 1.0).collect();
                for gap in gaps(&children, content, sides) {
                    list.quads.push(Quad::new(gap.x, gap.y, gap.width, gap.height).fill(GAP));
                }
                for child in &children {
                    outline(list, *child, GAP_LINE);
                }
                Color::rgba(132, 64, 200, 1.0)
            }
        }
    }

    /// 一个小标签：圆角的底和白字；左边对齐 `at`（层内的坐标）。`clamp` 给了时（窗口宽，层内和屏幕上横着差多少）
    /// 放不下时往左挪，不超出窗口
    #[allow(clippy::too_many_arguments, reason = "标签的几个尺寸")]
    fn paint_tag(&mut self, list: &mut DisplayList, block: &mut TextBlock, text: &str, size: f32, height: f32, pad: f32, at: [f32; 2], color: Color, clamp: Option<(f32, f32)>) {
        let style = TextStyle { size, line_height: 1.2, tabular: true, ..TextStyle::default() };
        block.update(|content, s| {
            if content != text {
                text.clone_into(content);
            }
            *s = style;
        });
        let [w, h] = block.measure(&mut self.text, None);
        let width = w + pad * 2.0;
        let x = match clamp {
            Some((viewport, dx)) => (at[0] - dx).min(viewport - width - 4.0).max(4.0) + dx,
            None => at[0],
        };
        let y = at[1];
        list.quads.push(Quad::new(x, y, width, height).fill(color).radius(4.0));
        let ink = Ink { color: TAG_TEXT, opacity: 1.0, gradient: 0 };
        block.paint_glyphs(&mut self.text, w, [x + pad, y + (height - h) / 2.0], &Affine::IDENTITY, ink, &[], &mut list.quads);
    }

    /// 轮廓上写的种类名
    fn outline_kind(&self, id: NodeId) -> &'static str {
        let overlays: Vec<NodeId> = Vec::new();
        self.describe(id, 0, &Default::default(), &overlays).kind
    }
}

/// 标签上的字：`标题  宽 × 高  说明`
fn tag_text(tag: &HighlightTag, rect: Rect) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if !tag.title.is_empty() {
        parts.push(tag.title.clone());
    }
    if tag.size {
        parts.push(format!("{} × {}", rect.width.round(), rect.height.round()));
    }
    if !tag.note.is_empty() {
        parts.push(tag.note.clone());
    }
    parts.join("  ")
}

/// `outer` 里去掉 `inner` 的那一圈里 `sides` 那几边：上下两条横着铺满，左右两条夹在中间
fn edges(list: &mut DisplayList, outer: Rect, inner: Rect, sides: Sides, color: Color) {
    let strips = [
        (Sides::TOP, outer.x, outer.y, outer.width, inner.y - outer.y),
        (Sides::BOTTOM, outer.x, inner.y + inner.height, outer.width, outer.y + outer.height - inner.y - inner.height),
        (Sides::LEFT, outer.x, inner.y, inner.x - outer.x, inner.height),
        (Sides::RIGHT, inner.x + inner.width, inner.y, outer.x + outer.width - inner.x - inner.width, inner.height),
    ];
    for (side, x, y, width, height) in strips {
        if sides.contains(side) && width > 0.0 && height > 0.0 {
            list.quads.push(Quad::new(x, y, width, height).fill(color));
        }
    }
}

/// 挨着的子元素之间空出来的地方（按子元素的顺序看前后两个）：后一个在前一个右边是左右之间的（高是两个合起来的高），
/// 在下面是上下之间的（宽是整个内容区，换行的一行一行之间也是）
fn gaps(children: &[Rect], content: Rect, sides: Sides) -> Vec<Rect> {
    let mut out = Vec::new();
    for pair in children.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (a_right, a_bottom) = (a.x + a.width, a.y + a.height);
        let overlap_y = b.y < a_bottom - 0.5 && a.y < b.y + b.height - 0.5;
        if overlap_y && b.x > a_right + 0.5 {
            if sides.contains(Sides::COLUMNS) {
                let (top, bottom) = (a.y.min(b.y), a_bottom.max(b.y + b.height));
                out.push(Rect { x: a_right, y: top, width: b.x - a_right, height: bottom - top });
            }
        } else if b.y > a_bottom + 0.5 && sides.contains(Sides::ROWS) {
            out.push(Rect { x: content.x, y: a_bottom, width: content.width, height: b.y - a_bottom });
        }
    }
    out
}

/// `outer` 里去掉 `inner` 的那一圈：四个长条
fn ring(list: &mut DisplayList, outer: Rect, inner: Rect, color: Color) {
    let strips = [
        (outer.x, outer.y, outer.width, inner.y - outer.y),
        (outer.x, inner.y + inner.height, outer.width, outer.y + outer.height - inner.y - inner.height),
        (outer.x, inner.y, inner.x - outer.x, inner.height),
        (inner.x + inner.width, inner.y, outer.x + outer.width - inner.x - inner.width, inner.height),
    ];
    for (x, y, width, height) in strips {
        if width > 0.0 && height > 0.0 {
            list.quads.push(Quad::new(x, y, width, height).fill(color));
        }
    }
}

/// 层表里每个元素的层号（层号从 1 起，0 是根层）
fn layer_index(layers: &[LayerInfo]) -> LayerIndex {
    let mut index = HashMap::with_capacity(layers.len());
    for (i, layer) in layers.iter().enumerate() {
        index.entry(layer.key).or_insert((i as u32 + 1, crate::tree::node::layer_node(layer.key)));
    }
    index
}
