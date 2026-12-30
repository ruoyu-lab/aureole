//! 旭日图视图（[`SunburstChart`]）：
//! - 与 [`crate::TreemapChart`] 共享同一套 [`crate::HierarchyNode`] 树形数据模型，零冗余；
//! - 多层同心环形扇区展开，120Hz 径向 + 角度双维度绽放入场；
//! - 点击任意有子节点的扇区下钻为新根层级，点击中心圆盘一键返回上一级；
//! - 扇区弧长或径向空间充足时自动渲染正向清晰内字，悬停同路径双向高亮 + 无边框滑行浮卡 + 矢量 SVG 导出。

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette as theme_palette;
use aureole::{
    Canvas, CanvasTextStyle, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, View, canvas,
    effect, memo, rad, signal, untracked,
};

use crate::anim::{DrillAnim, brighten, ease_out_cubic, ease_out_quart};
use crate::color_scale::ColorScale;
use crate::curve::donut_sector_path;
use crate::export::{SvgBuilder, sector_svg_d};
use crate::frame::{self, ChartFrame};
use crate::parts::{self, ChartPalette};
use crate::scale::{format_compact_number, format_precise_number};
use crate::state::{ChartHover, ChartHoverItem, SunburstState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};
use crate::treemap::{HierarchySource, IntoHierarchySource, HierarchyNode, derive_child_color, resolve_subtree};

/// 旭日图自定义画布叠加层回调（第 3 层扩展接口）。
pub type SunburstOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &SunburstLayout)>;

type SunburstClickFn = Rc<dyn Fn(&SunburstSector)>;

/// 旭日图中单个环形扇区的已求解几何与层级信息。
#[derive(Clone, Debug, PartialEq)]
pub struct SunburstSector {
    /// 从根节点出发的完整索引路径。
    pub path: Vec<usize>,
    /// 节点名称。
    pub name: String,
    /// 节点汇总数值。
    pub value: f64,
    /// 单位后缀。
    pub unit: String,
    /// 扇区填充主色。
    pub color: Color,
    /// 相对当前聚焦根的环层序号（`0` 为最内层）。
    pub depth: usize,
    /// 是否拥有下级子节点（可点击下钻）。
    pub has_children: bool,
    /// 起始弧度（`-PI/2` 为 12 点钟方向，顺时针递增）。
    pub start_angle: f32,
    /// 结束弧度。
    pub end_angle: f32,
    /// 中线弧度。
    pub mid_angle: f32,
    /// 内半径。
    pub inner_r: f32,
    /// 外半径。
    pub outer_r: f32,
    /// 相对当前聚焦视口总量的占比（`0.0..=1.0`）。
    pub ratio: f64,
    /// 相对直接父节点的占比（`0.0..=1.0`）。
    pub parent_ratio: f64,
    /// 父扇区在 `SunburstLayout.sectors` 中的序号（最内层为 `None`）。
    pub parent_sector: Option<usize>,
}

impl SunburstSector {
    /// 扇区视觉中点坐标 `[x, y]`。
    #[inline]
    pub fn mid_point(&self, center: [f32; 2]) -> [f32; 2] {
        let r = (self.inner_r + self.outer_r) * 0.5;
        [center[0] + r * self.mid_angle.cos(), center[1] + r * self.mid_angle.sin()]
    }
}

/// 旭日图命中检测结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SunburstHit {
    /// 命中中心返回圆盘。
    Center,
    /// 命中指定序号的扇区。
    Sector(usize),
}

/// 旭日图完整几何排版解（无界面求解结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct SunburstLayout {
    /// 画布逻辑尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 圆心坐标 `[cx, cy]`。
    pub center: [f32; 2],
    /// 中心圆盘半径（点击可返回上一级）。
    pub center_radius: f32,
    /// 最外圈半径。
    pub outer_radius: f32,
    /// 当前实际显示的环层数。
    pub ring_count: usize,
    /// 当前聚焦根名称。
    pub focus_name: String,
    /// 当前聚焦视口总数值。
    pub focus_total: f64,
    /// 当前聚焦视口继承单位。
    pub focus_unit: String,
    /// 面包屑路径 `[(名称, 索引路径)]`。
    pub breadcrumbs: Vec<(String, Vec<usize>)>,
    /// 全部已求解扇区列表。
    pub sectors: Vec<SunburstSector>,
}

impl SunburstLayout {
    /// 命中检测：识别中心圆盘或任意环层扇区。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<SunburstHit> {
        let dx = pt[0] - self.center[0];
        let dy = pt[1] - self.center[1];
        let dist = dx.hypot(dy);
        if dist <= self.center_radius {
            return Some(SunburstHit::Center);
        }
        if dist > self.outer_radius + 4.0 {
            return None;
        }
        let mut angle = dy.atan2(dx);
        if angle < -FRAC_PI_2 {
            angle += TAU;
        }
        for (i, sec) in self.sectors.iter().enumerate() {
            if dist >= sec.inner_r - 1.0 && dist <= sec.outer_r + 1.0 && angle >= sec.start_angle && angle <= sec.end_angle {
                return Some(SunburstHit::Sector(i));
            }
        }
        None
    }

    /// 判断扇区 `candidate` 是否与 `focus` 处于同一祖孙血缘路径上（用于同路径联动高亮）。
    pub fn is_same_lineage(&self, candidate: usize, focus: usize) -> bool {
        if candidate == focus {
            return true;
        }
        // candidate 是 focus 的祖先
        let mut cur = self.sectors.get(focus).and_then(|s| s.parent_sector);
        while let Some(p) = cur {
            if p == candidate {
                return true;
            }
            cur = self.sectors.get(p).and_then(|s| s.parent_sector);
        }
        // focus 是 candidate 的祖先
        let mut cur = self.sectors.get(candidate).and_then(|s| s.parent_sector);
        while let Some(p) = cur {
            if p == focus {
                return true;
            }
            cur = self.sectors.get(p).and_then(|s| s.parent_sector);
        }
        false
    }
}

/// 求解旭日图多层同心扇区几何布局。
pub fn solve_sunburst(
    canvas_size: [f32; 2],
    roots: &[HierarchyNode],
    drill_path: &[usize],
    root_label: &str,
    max_depth: usize,
    center_ratio: f32,
    pad_angle: f32,
    ring_gap: f32,
    pal: &ChartPalette,
) -> SunburstLayout {
    let w = canvas_size[0].max(60.0);
    let h = canvas_size[1].max(60.0);
    let cx = w * 0.5;
    let cy = h * 0.5;
    let outer_radius = (w.min(h) * 0.5 - 4.0).max(24.0);
    let center_radius = outer_radius * center_ratio.clamp(0.16, 0.42);
    let dark = theme_palette().background.is_dark();
    let sub = resolve_subtree(roots, drill_path, root_label, pal);

    if sub.nodes.is_empty() || sub.focus_total <= 1e-12 {
        return SunburstLayout {
            canvas_size: [w, h],
            center: [cx, cy],
            center_radius,
            outer_radius,
            ring_count: 0,
            focus_name: sub.focus_name,
            focus_total: 0.0,
            focus_unit: sub.inherited_unit,
            breadcrumbs: sub.breadcrumbs,
            sectors: Vec::new(),
        };
    }

    let max_d = max_depth.clamp(1, 5);
    let actual_depth = measure_tree_depth(sub.nodes, max_d).max(1);
    let gap = ring_gap.clamp(0.0, 6.0);
    let avail_r = (outer_radius - center_radius - gap * (actual_depth as f32)).max(12.0);
    let ring_w = avail_r / (actual_depth as f32);

    let mut sectors = Vec::new();
    build_sunburst_ring(
        &mut sectors,
        sub.nodes,
        &sub.base_path,
        None,
        0,
        actual_depth,
        -FRAC_PI_2,
        -FRAC_PI_2 + TAU,
        center_radius + gap,
        ring_w,
        gap,
        pad_angle.clamp(0.0, 0.05),
        sub.focus_total,
        sub.focus_total,
        &sub.inherited_unit,
        sub.inherited_color,
        pal,
        dark,
    );

    SunburstLayout {
        canvas_size: [w, h],
        center: [cx, cy],
        center_radius,
        outer_radius,
        ring_count: actual_depth,
        focus_name: sub.focus_name,
        focus_total: sub.focus_total,
        focus_unit: sub.inherited_unit,
        breadcrumbs: sub.breadcrumbs,
        sectors,
    }
}

fn measure_tree_depth(nodes: &[HierarchyNode], cap: usize) -> usize {
    if nodes.is_empty() || cap == 0 {
        return 0;
    }
    let mut best = 1usize;
    let mut stack: Vec<(&[HierarchyNode], usize)> = vec![(nodes, 1)];
    while let Some((level, depth)) = stack.pop() {
        best = best.max(depth);
        if best >= cap {
            return cap;
        }
        for n in level {
            if !n.children.is_empty() && n.total_value() > 0.0 {
                stack.push((&n.children, depth + 1));
            }
        }
    }
    best.min(cap)
}

struct SunburstPending<'a> {
    sector: SunburstSector,
    children: &'a [HierarchyNode],
    child_pad_angle: f32,
}

fn prepare_sunburst_ring<'a>(
    nodes: &'a [HierarchyNode],
    parent_path: &[usize],
    parent_sector: Option<usize>,
    depth: usize,
    a_start: f32,
    a_end: f32,
    r_inner: f32,
    ring_w: f32,
    pad_angle: f32,
    parent_total: f64,
    focus_total: f64,
    inherited_unit: &str,
    parent_color: Option<Color>,
    pal: &ChartPalette,
    dark: bool,
) -> Vec<SunburstPending<'a>> {
    let active: Vec<(usize, &HierarchyNode, f64)> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (i, n, n.total_value()))
        .filter(|(_, _, v)| v.is_finite() && *v > 0.0)
        .collect();
    if active.is_empty() || a_end <= a_start + 1e-4 {
        return Vec::new();
    }
    let sum_val: f64 = active.iter().map(|x| x.2).sum();
    if sum_val <= 1e-12 {
        return Vec::new();
    }
    let span = a_end - a_start;
    let r_outer = r_inner + ring_w;
    let count = active.len();
    let mut cursor = a_start;
    let mut pending = Vec::with_capacity(count);

    for (rank, (orig_idx, node, val)) in active.into_iter().enumerate() {
        let raw_sweep = ((val / sum_val) as f32) * span;
        let half_pad = if count > 1 || depth > 0 {
            (pad_angle * 0.5).min(raw_sweep * 0.25)
        } else {
            0.0
        };
        let s_ang = cursor + half_pad;
        let e_ang = (cursor + raw_sweep - half_pad).max(s_ang + 0.0015);
        cursor += raw_sweep;

        let color = node.color.unwrap_or_else(|| match parent_color {
            Some(pc) => derive_child_color(pc, rank, count, depth + 1, dark),
            None => pal.color_at(orig_idx),
        });
        let unit = if node.unit.is_empty() { inherited_unit.to_owned() } else { node.unit.clone() };
        let mut path = parent_path.to_vec();
        path.push(orig_idx);

        pending.push(SunburstPending {
            sector: SunburstSector {
                path,
                name: node.name.clone(),
                value: val,
                unit,
                color,
                depth,
                has_children: !node.children.is_empty(),
                start_angle: s_ang,
                end_angle: e_ang,
                mid_angle: (s_ang + e_ang) * 0.5,
                inner_r: r_inner,
                outer_r: r_outer,
                ratio: if focus_total > 1e-12 { (val / focus_total).clamp(0.0, 1.0) } else { 0.0 },
                parent_ratio: if parent_total > 1e-12 { (val / parent_total).clamp(0.0, 1.0) } else { 0.0 },
                parent_sector,
            },
            children: &node.children,
            child_pad_angle: pad_angle * 0.85,
        });
    }
    // 反转后配合栈顶 pop，保持与前序递归完全一致的扇区顺序与父序号引用
    pending.reverse();
    pending
}

fn build_sunburst_ring(
    out: &mut Vec<SunburstSector>,
    nodes: &[HierarchyNode],
    parent_path: &[usize],
    parent_sector: Option<usize>,
    depth: usize,
    max_depth: usize,
    a_start: f32,
    a_end: f32,
    r_inner: f32,
    ring_w: f32,
    ring_gap: f32,
    pad_angle: f32,
    parent_total: f64,
    focus_total: f64,
    inherited_unit: &str,
    parent_color: Option<Color>,
    pal: &ChartPalette,
    dark: bool,
) {
    let mut stack: Vec<Vec<SunburstPending<'_>>> = Vec::new();
    let root_ring = prepare_sunburst_ring(
        nodes,
        parent_path,
        parent_sector,
        depth,
        a_start,
        a_end,
        r_inner,
        ring_w,
        pad_angle,
        parent_total,
        focus_total,
        inherited_unit,
        parent_color,
        pal,
        dark,
    );
    if !root_ring.is_empty() {
        stack.push(root_ring);
    }

    while let Some(ring) = stack.last_mut() {
        let Some(entry) = ring.pop() else {
            stack.pop();
            continue;
        };
        let my_idx = out.len();
        out.push(entry.sector);
        let sec = &out[my_idx];
        if !entry.children.is_empty() && sec.depth + 1 < max_depth {
            let next_ring = prepare_sunburst_ring(
                entry.children,
                &sec.path,
                Some(my_idx),
                sec.depth + 1,
                sec.start_angle,
                sec.end_angle,
                sec.outer_r + ring_gap,
                ring_w,
                entry.child_pad_angle,
                sec.value,
                focus_total,
                &sec.unit,
                Some(sec.color),
                pal,
                dark,
            );
            if !next_ring.is_empty() {
                stack.push(next_ring);
            }
        }
    }
}

/// 将旭日图快照导出为纯矢量 SVG 文档字符串。
pub fn export_sunburst_svg(layout: &SunburstLayout, pal: &ChartPalette) -> String {
    let [w, h] = layout.canvas_size;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));
    let [cx, cy] = layout.center;

    for sec in &layout.sectors {
        let d = sector_svg_d(cx, cy, sec.inner_r, sec.outer_r, sec.start_angle, sec.end_angle);
        svg.path(&d, Some(sec.color), None);

        let sweep = sec.end_angle - sec.start_angle;
        let mid_r = (sec.inner_r + sec.outer_r) * 0.5;
        let dr = sec.outer_r - sec.inner_r;
        let arc_len = mid_r * sweep;
        let font_sz = (pal.tick_font_size - 0.5).clamp(9.5, 11.5);
        let tw = estimate_text_width(&sec.name, font_sz);
        if arc_len >= tw + 10.0 && dr >= 18.0 {
            let [tx, ty] = sec.mid_point(layout.center);
            let rot_deg = normalize_upright_angle(sec.mid_angle + FRAC_PI_2).to_degrees();
            svg.text_rotated(tx, ty, rot_deg, &sec.name, font_sz, 600, ColorScale::contrast_text(sec.color), "middle");
        }
    }

    svg.fill_circle(cx, cy, (layout.center_radius - 2.0).max(6.0), pal.surface);
    svg.text(cx, cy - 6.0, &layout.focus_name, pal.axis_title_size, 600, pal.text, "middle");
    let total_txt = format!("{}{}", format_compact_number(layout.focus_total), layout.focus_unit);
    svg.text(cx, cy + 10.0, &total_txt, pal.tick_font_size, 500, pal.label, "middle");

    svg.finish()
}

/// 创建旭日图构建器（直接接收 [`crate::HierarchyNode`] 树形数据）。
pub fn sunburst_chart(nodes: impl IntoHierarchySource) -> SunburstChart {
    SunburstChart::new(nodes)
}

/// 旭日图组件：用于多层级比例结构展示，支持点击扇区下钻、点击中心返回、同路径高亮与矢量 SVG 导出。
pub struct SunburstChart {
    source: HierarchySource,
    title: Option<String>,
    subtitle: Option<String>,
    root_label: String,
    max_depth: usize,
    center_ratio: f32,
    pad_angle: f32,
    ring_gap: f32,
    show_labels: bool,
    show_breadcrumb: bool,
    state: Option<SunburstState>,
    palette: Option<ChartPalette>,
    animated: bool,
    interactive: bool,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<SunburstOverlayDrawFn>,
    on_click: Option<SunburstClickFn>,
    root_style: Style,
    tooltip_style: Style,
    empty_text: String,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl SunburstChart {
    /// 创建旭日图构建器。
    pub fn new(nodes: impl IntoHierarchySource) -> Self {
        Self {
            source: nodes.into_hierarchy_source(),
            title: None,
            subtitle: None,
            root_label: "总计".to_owned(),
            max_depth: 3,
            center_ratio: 0.24,
            pad_angle: 0.014,
            ring_gap: 2.5,
            show_labels: true,
            show_breadcrumb: true,
            state: None,
            palette: None,
            animated: true,
            interactive: true,
            tooltip_view: None,
            overlay_draw: None,
            on_click: None,
            root_style: Style::new(),
            tooltip_style: Style::new(),
            empty_text: "暂无层级数据".to_owned(),
            aria_label: None,
            after: Vec::new(),
        }
    }

    /// 设置主标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 设置副标题。
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 设置根节点中心名称（默认 `"总计"`）。
    pub fn root_label(mut self, label: impl Into<String>) -> Self {
        self.root_label = label.into();
        self
    }

    /// 设置最多同时展示的同心环层数（默认 `3`，范围 `1..=5`）。
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth.clamp(1, 5);
        self
    }

    /// 设置中心圆盘半径占外半径比例（默认 `0.26`）。
    pub fn center_ratio(mut self, ratio: f32) -> Self {
        self.center_ratio = ratio.clamp(0.16, 0.42);
        self
    }

    /// 设置相邻扇区缝隙角（弧度，默认 `0.014`）。
    pub fn pad_angle(mut self, radians: f32) -> Self {
        self.pad_angle = radians.clamp(0.0, 0.05);
        self
    }

    /// 设置相邻环层之间的径向间隙（像素，默认 `2.5`）。
    pub fn ring_gap(mut self, px: f32) -> Self {
        self.ring_gap = px.clamp(0.0, 6.0);
        self
    }

    /// 开关扇区内文字标签（默认开启）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 开关顶部面包屑导航（默认开启）。
    pub fn show_breadcrumb(mut self, show: bool) -> Self {
        self.show_breadcrumb = show;
        self
    }

    /// 绑定外部无头 [`SunburstState`]。
    pub fn state(mut self, state: SunburstState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关 120Hz 径向+角度双维度绽放与交互动效（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 开关悬停、下钻与键盘导航交互（默认开启）。
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 自定义悬停浮卡内容（第 2 层插槽）。
    pub fn tooltip_view<V: View + 'static>(mut self, f: impl Fn(&ChartHover) -> V + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(move |h| f(h).into_element()));
        self
    }

    /// 追加自定义画布叠绘（第 3 层扩展）。
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &SunburstLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 扇区点击回调。
    pub fn on_click(mut self, f: impl Fn(&SunburstSector) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    /// 追加根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 追加悬停浮卡外框样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 设置无障碍名称。
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// 构建旭日图元素树。
    pub fn build(self) -> Element {
        let scene = SunburstScene::new(&self);
        let canvas = scene.canvas(self.overlay_draw);
        let card = scene.clone();
        let size = frame::stage_size(scene.stage_bounds);
        let tooltip = build_tooltip_layer(move || card.hover_card(), size, self.tooltip_style, self.tooltip_view, self.animated);
        let SunburstScene { state, layout, .. } = scene;
        let has_data = memo(move || !layout.with(|l| l.sectors.is_empty()));
        let empty = frame::empty_layer("charts:sunburst-empty", has_data, self.empty_text);
        let label = self.aria_label.or_else(|| self.title.clone()).unwrap_or_else(|| "旭日图".to_owned());
        let stage = scene.stage(label, self.on_click).child(canvas).child(tooltip).child(empty);
        let crumbs = self.show_breadcrumb.then(|| {
            let crumbs = move || layout.with(|l| l.breadcrumbs.clone());
            frame::breadcrumb("charts:sunburst-breadcrumb", "charts:sunburst-crumb", crumbs, move |path| state.drill_to(path))
        });
        ChartFrame {
            name: "charts:sunburst-root",
            style: self.root_style,
            title: self.title,
            subtitle: self.subtitle,
            after: self.after,
        }
        .stack(crumbs.into_iter().chain([stage]))
    }
}

impl ElementMethods for SunburstChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for SunburstChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 一张旭日图里各部分共用的句柄与选项。
#[derive(Clone)]
struct SunburstScene {
    state: SunburstState,
    root_label: Rc<String>,
    shape: SunburstShape,
    show_labels: bool,
    interactive: bool,
    stage_bounds: Signal<Rect>,
    pointer_pos: Signal<[f32; 2]>,
    hover_center: Signal<bool>,
    palette: Memo<ChartPalette>,
    nodes: Memo<Vec<HierarchyNode>>,
    layout: Memo<SunburstLayout>,
    anim: DrillAnim,
}

/// 决定扇区几何的选项。
#[derive(Clone, Copy)]
struct SunburstShape {
    max_depth: usize,
    center_ratio: f32,
    pad_angle: f32,
    ring_gap: f32,
}

impl SunburstShape {
    fn solve(self, size: [f32; 2], nodes: &[HierarchyNode], drill: &[usize], root_label: &str, pal: &ChartPalette) -> SunburstLayout {
        let Self { max_depth, center_ratio, pad_angle, ring_gap } = self;
        solve_sunburst(size, nodes, drill, root_label, max_depth, center_ratio, pad_angle, ring_gap, pal)
    }
}

impl SunburstScene {
    fn new(chart: &SunburstChart) -> Self {
        let state = chart.state.unwrap_or_default();
        let shape = SunburstShape {
            max_depth: chart.max_depth,
            center_ratio: chart.center_ratio,
            pad_angle: chart.pad_angle,
            ring_gap: chart.ring_gap,
        };
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 360.0, height: 300.0 });
        let pointer_pos = signal([0.0_f32, 0.0]);
        let hover_center = signal(false);
        let root_label = Rc::new(chart.root_label.clone());
        let custom_palette = chart.palette.clone();
        let palette = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));
        let source = Rc::clone(&chart.source);
        let nodes = memo(move || source());
        let label = Rc::clone(&root_label);
        let layout = memo(move || {
            let nodes = nodes.get();
            let drill = state.drill_path();
            let b = stage_bounds.get();
            let sz = [b.width.max(120.0), b.height.max(120.0)];
            shape.solve(sz, &nodes, &drill, &label, &palette.get())
        });
        let scene = Self {
            state,
            root_label,
            shape,
            show_labels: chart.show_labels,
            interactive: chart.interactive,
            stage_bounds,
            pointer_pos,
            hover_center,
            palette,
            nodes,
            layout,
            anim: DrillAnim::new(chart.animated, 0.56, 0.04),
        };
        scene.watch_drill();
        scene.register_exporter();
        scene
    }

    /// 换层级时重新展开，悬停变化时淡入淡出。
    fn watch_drill(&self) {
        let Self { state, layout, .. } = *self;
        let anim = self.anim.clone();
        effect(move || {
            let drill = state.drill_path();
            let _ = state.hovered();
            let count = layout.with(|l| l.sectors.len());
            anim.update(drill, count, move || state.hovered());
        });
    }

    fn register_exporter(&self) {
        let Self { layout, palette, .. } = *self;
        self.state.set_exporter(Rc::new(move || {
            untracked(|| {
                let layout = layout.get();
                let pal = palette.get();
                export_sunburst_svg(&layout, &pal)
            })
        }));
    }

    fn canvas(&self, overlay_draw: Option<SunburstOverlayDrawFn>) -> Element {
        let scene = self.clone();
        canvas(move |cx: &mut Canvas| scene.paint(cx, overlay_draw.as_ref()))
            .name("charts:sunburst-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
    }

    fn paint(&self, cx: &mut Canvas, overlay_draw: Option<&SunburstOverlayDrawFn>) {
        self.anim.subscribe();
        let sz = cx.size();
        if sz[0] <= 2.0 || sz[1] <= 2.0 {
            return;
        }
        let nodes = self.nodes.get();
        let drill = self.state.drill_path();
        let pal = self.palette.get();
        let layout = self.shape.solve(sz, &nodes, &drill, &self.root_label, &pal);
        if layout.sectors.is_empty() {
            return;
        }

        let hovered = self.state.hovered();
        let on_center = self.hover_center.get();
        self.paint_sectors(cx, &layout, &pal, hovered);
        paint_sunburst_center(cx, &layout, &pal, hovered, on_center, !drill.is_empty());

        if let Some(draw) = overlay_draw {
            draw(cx, &layout);
        }
    }

    /// 各层扇区（顺时针扫开、由内向外伸展）与扇区内的名字。
    fn paint_sectors(&self, cx: &mut Canvas, layout: &SunburstLayout, pal: &ChartPalette, hovered: Option<usize>) {
        let ring_gap = self.shape.ring_gap;
        let anim = self.anim.progress();
        let raw_t = anim.bloom;
        let sweep_limit = -FRAC_PI_2 + TAU * ease_out_quart(raw_t);
        let cr = if pal.bar_radius > 0.0 { pal.bar_radius.min(4.0) } else { 0.0 };
        let [cx0, cy0] = layout.center;

        for (idx, sec) in layout.sectors.iter().enumerate() {
            let end_a = sec.end_angle.min(sweep_limit);
            if end_a <= sec.start_angle + 0.0015 {
                continue;
            }
            let depth_delay = (sec.depth as f32) * 0.14;
            let radial_t = ease_out_cubic(((raw_t - depth_delay) / (1.0 - depth_delay).max(0.25)).clamp(0.0, 1.0));
            if radial_t <= 0.005 {
                continue;
            }
            let fw = anim.focus_of(idx);
            let in_lineage = hovered.is_none_or(|h| layout.is_same_lineage(idx, h));
            let alpha = if in_lineage { 0.94 + 0.06 * fw } else { 0.30 };
            let fill_col = if fw > 0.01 { brighten(sec.color, 0.04 * fw) } else { sec.color };

            let dr = (sec.outer_r - sec.inner_r) * radial_t;
            let r_in = sec.inner_r;
            let pop = if sec.depth + 1 < layout.ring_count {
                (ring_gap * 0.6).min(1.8) * fw
            } else {
                3.5 * fw
            };
            let r_out = r_in + dr + pop;

            let path = donut_sector_path(cx0, cy0, r_in, r_out, sec.start_angle, end_a, cr);
            cx.fill_path(&path, fill_col.with_alpha(alpha));

            if self.show_labels && radial_t > 0.70 && end_a >= sec.end_angle - 0.01 {
                let fade = ((radial_t - 0.70) / 0.30).clamp(0.0, 1.0) * if in_lineage { 1.0 } else { 0.35 };
                paint_sector_label(cx, layout.center, sec, [r_in, r_out], dr, fade, pal);
            }
        }
    }

    /// 当前悬停扇区的浮卡内容。
    fn hover_card(&self) -> Option<ChartHover> {
        if !self.interactive {
            return None;
        }
        let idx = self.state.hovered()?;
        let layout = self.layout.get();
        let sec = layout.sectors.get(idx)?;
        let p = self.pointer_pos.get();
        let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { sec.mid_point(layout.center) };
        let mut items = vec![
            ChartHoverItem {
                series_index: idx,
                name: "数值".to_owned(),
                color: sec.color,
                value: sec.value,
                formatted_value: format!("{}{}", format_precise_number(sec.value), sec.unit),
                point: sec.mid_point(layout.center),
                point_label: None,
            },
            ChartHoverItem {
                series_index: idx,
                name: "上级占比".to_owned(),
                color: sec.color,
                value: sec.parent_ratio * 100.0,
                formatted_value: format!("{:.1}%", sec.parent_ratio * 100.0),
                point: sec.mid_point(layout.center),
                point_label: None,
            },
            ChartHoverItem {
                series_index: idx,
                name: "当前视图占比".to_owned(),
                color: sec.color,
                value: sec.ratio * 100.0,
                formatted_value: format!("{:.1}%", sec.ratio * 100.0),
                point: sec.mid_point(layout.center),
                point_label: None,
            },
        ];
        if sec.has_children {
            items.push(ChartHoverItem {
                series_index: idx,
                name: "交互".to_owned(),
                color: sec.color,
                value: 0.0,
                formatted_value: "点击下钻聚焦".to_owned(),
                point: sec.mid_point(layout.center),
                point_label: None,
            });
        }
        Some(ChartHover {
            title: sec.name.clone(),
            x_value: idx as f64,
            anchor,
            items,
        })
    }

    /// 互动舞台：指针、点击与键盘。
    fn stage(&self, label: String, on_click: Option<SunburstClickFn>) -> Element {
        let Self { state, interactive, pointer_pos, hover_center, stage_bounds, layout: layout_memo, .. } = *self;
        let anim = self.anim.clone();
        frame::stage("charts:sunburst-stage", [180.0, 180.0], stage_bounds, interactive, label)
            .on_mount(move || anim.mount(move || state.hovered()))
            .on_pointer_move(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set_if_changed(ev.position);
                let layout = layout_memo.get_untracked();
                match layout.hit_test(ev.position) {
                    Some(SunburstHit::Center) => {
                        hover_center.set_if_changed(true);
                        state.set_hovered(None);
                    }
                    Some(SunburstHit::Sector(idx)) => {
                        hover_center.set_if_changed(false);
                        state.set_hovered(Some(idx));
                    }
                    None => {
                        hover_center.set_if_changed(false);
                        state.set_hovered(None);
                    }
                }
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                pointer_pos.set_if_changed([0.0, 0.0]);
                hover_center.set_if_changed(false);
                state.set_hovered(None);
            })
            .on_pointer_down(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                match layout.hit_test(ev.position) {
                    Some(SunburstHit::Center) => {
                        state.drill_up();
                    }
                    Some(SunburstHit::Sector(idx)) => {
                        let sec = &layout.sectors[idx];
                        if let Some(cb) = &on_click {
                            cb(sec);
                        }
                        if sec.has_children {
                            state.drill_to(sec.path.clone());
                        }
                    }
                    None => {}
                }
            })
            .on_key_down(move |ev: &KeyEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if layout.sectors.is_empty() {
                    return;
                }
                let cur = state.hovered();
                match &ev.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = cur.map_or(0, |i| (i + 1) % layout.sectors.len());
                        state.set_hovered(Some(next));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let prev = match cur {
                            Some(0) | None => layout.sectors.len() - 1,
                            Some(i) => i - 1,
                        };
                        state.set_hovered(Some(prev));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        if let Some(i) = cur
                            && let Some(sec) = layout.sectors.get(i)
                            && sec.has_children
                        {
                            state.drill_to(sec.path.clone());
                            ev.stop_propagation();
                        }
                    }
                    Key::Named(NamedKey::Backspace | NamedKey::Escape) => {
                        if !untracked(|| state.drill_path()).is_empty() {
                            state.drill_up();
                        } else {
                            state.set_hovered(None);
                        }
                        ev.stop_propagation();
                    }
                    _ => {}
                }
            })
    }
}

/// 扇区里的名字：先试沿弧线放，再试沿半径放，都放不下就缩小字号截断，再不行不画。
fn paint_sector_label(cx: &mut Canvas, center: [f32; 2], sec: &SunburstSector, [r_in, r_out]: [f32; 2], dr: f32, fade: f32, pal: &ChartPalette) {
    let sweep = sec.end_angle - sec.start_angle;
    let mid_r = (r_in + r_out) * 0.5;
    let arc_len = mid_r * sweep;
    let base_sz = (pal.tick_font_size - if sec.depth >= 2 { 1.0 } else { 0.0 }).clamp(9.5, 11.5);
    let fg = ColorScale::contrast_text(sec.color).with_alpha(fade);
    let weight = if sec.depth == 0 { 600.0 } else { 500.0 };
    let measure = |s: &str, sz: f32| {
        let st = CanvasTextStyle::new(sz).font_weight(weight);
        cx.text_metrics(s, &st).map_or_else(|| estimate_text_width(s, sz), |m| m.width)
    };

    let tan_avail = (arc_len - 8.0).max(0.0);
    let rad_avail = (dr - 8.0).max(0.0);
    let tw = measure(&sec.name, base_sz);
    let (label, size, angle) = if dr >= 17.0 && tan_avail >= tw {
        (sec.name.clone(), base_sz, sec.mid_angle + FRAC_PI_2)
    } else if arc_len >= 15.0 && rad_avail >= tw {
        (sec.name.clone(), base_sz, sec.mid_angle)
    } else if dr >= 17.0 && tan_avail >= 24.0 {
        let small_sz = 9.5;
        let truncated = crate::treemap::truncate_to_width(&sec.name, tan_avail, small_sz, |s| measure(s, small_sz));
        if truncated.is_empty() {
            return;
        }
        (truncated, small_sz, sec.mid_angle + FRAC_PI_2)
    } else {
        return;
    };

    let (sin_m, cos_m) = sec.mid_angle.sin_cos();
    let style = CanvasTextStyle::new(size).color(fg).font_weight(weight).align(Align::Center, Align::Center);
    cx.save();
    cx.translate(center[0] + mid_r * cos_m, center[1] + mid_r * sin_m);
    cx.rotate(rad(normalize_upright_angle(angle)));
    cx.text(0.0, 0.0, label.as_str(), &style);
    cx.restore();
}

/// 中心圆盘：显示当前层级汇总或悬停扇区速览；下钻时点击返回上级。
fn paint_sunburst_center(cx: &mut Canvas, layout: &SunburstLayout, pal: &ChartPalette, hovered: Option<usize>, on_center: bool, can_back: bool) {
    let [cx0, cy0] = layout.center;
    let dark = theme_palette().background.is_dark();
    let disc_r = (layout.center_radius - 2.0).max(12.0);
    cx.fill_circle(cx0, cy0, disc_r, pal.surface);
    if on_center && can_back {
        let hover_factor = if dark { 0.9 } else { 1.8 };
        cx.fill_circle(cx0, cy0, disc_r, parts::scale_alpha(pal.bar_track, hover_factor));
        cx.stroke_circle(cx0, cy0, disc_r, 1.25, pal.axis);
    }

    let (center_title, center_val, sub_hint) = match hovered.and_then(|i| layout.sectors.get(i)) {
        Some(sec) => (
            sec.name.clone(),
            format!("{}{}", format_compact_number(sec.value), sec.unit),
            Some(format!("{:.1}%", sec.ratio * 100.0)),
        ),
        None => (
            layout.focus_name.clone(),
            format!("{}{}", format_compact_number(layout.focus_total), layout.focus_unit),
            if can_back { Some("点击返回".to_owned()) } else { None },
        ),
    };

    let val_sz = (disc_r * 0.34).clamp(10.0, 17.0);
    let title_sz = (disc_r * 0.24).clamp(9.0, 12.0);
    let val_style = CanvasTextStyle::new(val_sz)
        .color(pal.text)
        .font_weight(700.0)
        .align(Align::Center, Align::Center);
    let title_style = CanvasTextStyle::new(title_sz)
        .color(pal.label)
        .font_weight(500.0)
        .align(Align::Center, Align::Center);

    if disc_r >= 18.0 {
        if let Some(hint) = sub_hint {
            let hint_style = CanvasTextStyle::new((title_sz - 1.0).max(9.0))
                .color(if can_back && hovered.is_none() { pal.color_at(0) } else { pal.label })
                .font_weight(500.0)
                .align(Align::Center, Align::Center);
            cx.text(cx0, cy0 - val_sz * 0.78, center_title, &title_style);
            cx.text(cx0, cy0 + 1.0, center_val, &val_style);
            if disc_r >= 34.0 {
                cx.text(cx0, cy0 + val_sz * 0.85, hint, &hint_style);
            }
        } else {
            cx.text(cx0, cy0 - title_sz * 0.65, center_title, &title_style);
            cx.text(cx0, cy0 + val_sz * 0.45, center_val, &val_style);
        }
    }
}

/// 将任意角度规整到 `(-PI/2, PI/2]` 区间，确保旋转文字永远正向可读、绝不倒置。
fn normalize_upright_angle(angle: f32) -> f32 {
    let mut a = (angle + PI).rem_euclid(TAU) - PI;
    if a > FRAC_PI_2 {
        a -= PI;
    } else if a <= -FRAC_PI_2 {
        a += PI;
    }
    a
}

fn estimate_text_width(s: &str, font_size: f32) -> f32 {
    s.chars().map(|ch| if ch.is_ascii() { font_size * 0.56 } else { font_size * 1.0 }).sum()
}
