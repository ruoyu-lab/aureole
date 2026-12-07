//! 桑基图视图（[`SankeyChart`]）：
//! - 多列拓扑排布 + Barycenter 迭代交叉最小化优化；
//! - 三次贝塞尔平滑等宽双色渐变流向丝带 + 柔和圆角节点柱头；
//! - 悬停节点或链路时双向追溯高亮完整上下游通路并柔化无关支路；
//! - 120Hz 左→右丝滑展开动效、无边框滑行浮卡、键盘导航与矢量 SVG 导出。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Canvas, CanvasTextStyle, Cursor, ElementMethods, Gradient, Key, KeyEvent, NamedKey, PointerEvent, Rect, Role,
    VectorPath, View, canvas, deg, effect, memo, signal, untracked,
};

use crate::anim::{AnimLoop, MountIntro, clock_secs, ease_out_cubic, ease_out_quart, exp_approach};
use crate::curve::rounded_bar_path;
use crate::export::SvgBuilder;
use crate::layout::PlotRect;
use crate::parts::{self, ChartPalette};
use crate::scale::{format_compact_number, format_precise_number};
use crate::state::{ChartHover, ChartHoverItem, SankeyState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 桑基图自定义画布叠加层回调（第 3 层扩展接口）。
pub type SankeyOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &SankeyLayout)>;

type SankeyLinkSource = Rc<dyn Fn() -> Vec<SankeyLink>>;
type SankeyNodeClickFn = Rc<dyn Fn(usize, &SankeyNodeLayout)>;

/// 桑基图节点定义。
#[derive(Clone, Debug, PartialEq)]
pub struct SankeyNode {
    /// 节点名称。
    pub name: String,
    /// 可选显式颜色（`None` 时按主题色板自动循环分配）。
    pub color: Option<Color>,
    /// 可选显式所在列号（`None` 时按拓扑最长路径自动求解）。
    pub layer: Option<usize>,
}

impl SankeyNode {
    /// 创建桑基图节点。
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), color: None, layer: None }
    }

    /// 指定节点显式颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 显式锁定节点所在列号（从 `0` 开始）。
    pub fn layer(mut self, layer: usize) -> Self {
        self.layer = Some(layer);
        self
    }
}

/// 桑基图有向流量链路定义。
#[derive(Clone, Debug, PartialEq)]
pub struct SankeyLink {
    /// 起点节点索引（对应节点列表下标）。
    pub source: usize,
    /// 终点节点索引。
    pub target: usize,
    /// 流量数值（需为正数）。
    pub value: f64,
    /// 可选自定义丝带颜色（`None` 时自动使用起止节点双色平滑渐变）。
    pub color: Option<Color>,
}

impl SankeyLink {
    /// 创建有向流量链路。
    pub fn new(source: usize, target: usize, value: f64) -> Self {
        Self {
            source,
            target,
            value: if value.is_finite() { value.max(0.0) } else { 0.0 },
            color: None,
        }
    }

    /// 指定丝带单色覆盖。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 可转换为桑基图链路列表数据源的类型（静态集合或响应式闭包）。
pub trait IntoSankeyLinks {
    /// 转换为内部统一链路数据源闭包。
    fn into_sankey_links(self) -> SankeyLinkSource;
}

impl IntoSankeyLinks for Vec<SankeyLink> {
    fn into_sankey_links(self) -> SankeyLinkSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoSankeyLinks for [SankeyLink; N] {
    fn into_sankey_links(self) -> SankeyLinkSource {
        self.to_vec().into_sankey_links()
    }
}

impl<F: Fn() -> Vec<SankeyLink> + 'static> IntoSankeyLinks for F {
    fn into_sankey_links(self) -> SankeyLinkSource {
        Rc::new(self)
    }
}

/// 桑基图单个已求解节点的几何与汇总信息。
#[derive(Clone, Debug, PartialEq)]
pub struct SankeyNodeLayout {
    /// 原始节点索引。
    pub index: usize,
    /// 节点名称。
    pub name: String,
    /// 所在拓扑列号（从 `0` 开始）。
    pub layer: usize,
    /// 节点流量值（取总流入与总流出的较大值）。
    pub value: f64,
    /// 总流入量。
    pub inflow: f64,
    /// 总流出量。
    pub outflow: f64,
    /// 渲染颜色。
    pub color: Color,
    /// 节点柱矩形左上角 X。
    pub x: f32,
    /// 节点柱矩形左上角 Y。
    pub y: f32,
    /// 节点柱宽度。
    pub width: f32,
    /// 节点柱高度。
    pub height: f32,
}

impl SankeyNodeLayout {
    /// 节点柱中心点 `[cx, cy]`。
    #[inline]
    pub fn center(&self) -> [f32; 2] {
        [self.x + self.width * 0.5, self.y + self.height * 0.5]
    }
}

/// 桑基图单条已求解流向丝带的几何信息。
#[derive(Clone, Debug, PartialEq)]
pub struct SankeyLinkLayout {
    /// 原始链路索引。
    pub index: usize,
    /// 起点节点索引。
    pub source: usize,
    /// 终点节点索引。
    pub target: usize,
    /// 流量数值。
    pub value: f64,
    /// 丝带起点侧颜色。
    pub source_color: Color,
    /// 丝带终点侧颜色。
    pub target_color: Color,
    /// 起点 X（源节点右边缘）。
    pub x0: f32,
    /// 终点 X（目标节点左边缘）。
    pub x1: f32,
    /// 起点中心 Y。
    pub y0: f32,
    /// 终点中心 Y。
    pub y1: f32,
    /// 丝带垂直厚度（像素）。
    pub thickness: f32,
}

impl SankeyLinkLayout {
    /// 构造三次贝塞尔闭合丝带矢量路径。
    pub fn ribbon_path(&self) -> VectorPath {
        let half = (self.thickness * 0.5).max(0.75);
        let mx = (self.x0 + self.x1) * 0.5;
        let y0_top = self.y0 - half;
        let y0_bot = self.y0 + half;
        let y1_top = self.y1 - half;
        let y1_bot = self.y1 + half;
        VectorPath::builder()
            .move_to(self.x0, y0_top)
            .curve_to(mx, y0_top, mx, y1_top, self.x1, y1_top)
            .line_to(self.x1, y1_bot)
            .curve_to(mx, y1_bot, mx, y0_bot, self.x0, y0_bot)
            .close()
            .build()
    }

    /// 丝带中心点 `[x, y]`。
    #[inline]
    pub fn mid_point(&self) -> [f32; 2] {
        [(self.x0 + self.x1) * 0.5, (self.y0 + self.y1) * 0.5]
    }

    /// 在水平坐标 `px` 处求丝带中心线的近似 Y 坐标。
    fn center_y_at(&self, px: f32) -> f32 {
        let span = (self.x1 - self.x0).max(1e-3);
        let u = ((px - self.x0) / span).clamp(0.0, 1.0);
        // 对于水平对称控制点 (mx, y0), (mx, y1)，反解三次贝塞尔参数 t（3 次牛顿迭代即达 1e-5 精度）
        let mut t = u;
        for _ in 0..3 {
            let mt = 1.0 - t;
            let x_norm = 1.5 * mt * mt * t + 1.5 * mt * t * t + t * t * t;
            let dx_dt = 1.5 * mt * mt + 3.0 * mt * t - 1.5 * t * t + 3.0 * t * t;
            if dx_dt.abs() > 1e-4 {
                t = (t - (x_norm - u) / dx_dt).clamp(0.0, 1.0);
            }
        }
        let mt = 1.0 - t;
        let w0 = mt * mt * mt + 3.0 * mt * mt * t;
        let w1 = 3.0 * mt * t * t + t * t * t;
        self.y0 * w0 + self.y1 * w1
    }
}

/// 桑基图命中检测结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SankeyHit {
    /// 命中节点柱。
    Node(usize),
    /// 命中流向丝带。
    Link(usize),
}

/// 桑基图完整几何布局解（无界面求解结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct SankeyLayout {
    /// 画布逻辑尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 主绘图区矩形。
    pub plot: PlotRect,
    /// 总列数。
    pub layer_count: usize,
    /// 全部已求解节点布局。
    pub nodes: Vec<SankeyNodeLayout>,
    /// 全部已求解链路布局。
    pub links: Vec<SankeyLinkLayout>,
}

impl SankeyLayout {
    /// 命中检测：优先命中节点柱，其次命中三次贝塞尔丝带。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<SankeyHit> {
        let [px, py] = pt;
        for n in &self.nodes {
            if px >= n.x - 2.0 && px <= n.x + n.width + 2.0 && py >= n.y - 2.0 && py <= n.y + n.height + 2.0 {
                return Some(SankeyHit::Node(n.index));
            }
        }
        let mut best_link: Option<(usize, f32)> = None;
        for (li, l) in self.links.iter().enumerate() {
            if px >= l.x0 - 2.0 && px <= l.x1 + 2.0 {
                let cy = l.center_y_at(px);
                let dist = (py - cy).abs();
                let half = (l.thickness * 0.5).max(3.5);
                if dist <= half + 2.5 && best_link.is_none_or(|(_, d)| dist < d) {
                    best_link = Some((li, dist));
                }
            }
        }
        best_link.map(|(li, _)| SankeyHit::Link(li))
    }

    /// 双向追溯与指定节点或链路相连的完整上下游通路，返回 `(高亮节点掩码, 高亮链路掩码)`。
    pub fn trace_path(&self, focus: SankeyHit) -> (Vec<bool>, Vec<bool>) {
        let mut node_on = vec![false; self.nodes.len()];
        let mut link_on = vec![false; self.links.len()];
        let mut up_q = VecDeque::new();
        let mut dn_q = VecDeque::new();

        match focus {
            SankeyHit::Node(ni) => {
                if ni < node_on.len() {
                    node_on[ni] = true;
                    up_q.push_back(ni);
                    dn_q.push_back(ni);
                }
            }
            SankeyHit::Link(li) => {
                if let Some(l) = self.links.get(li) {
                    link_on[li] = true;
                    if l.source < node_on.len() {
                        node_on[l.source] = true;
                        up_q.push_back(l.source);
                    }
                    if l.target < node_on.len() {
                        node_on[l.target] = true;
                        dn_q.push_back(l.target);
                    }
                }
            }
        }

        // 向上游追溯
        let mut up_vis = vec![false; self.nodes.len()];
        while let Some(cur) = up_q.pop_front() {
            if up_vis[cur] {
                continue;
            }
            up_vis[cur] = true;
            for (li, l) in self.links.iter().enumerate() {
                if l.target == cur {
                    link_on[li] = true;
                    if l.source < node_on.len() {
                        node_on[l.source] = true;
                        if !up_vis[l.source] {
                            up_q.push_back(l.source);
                        }
                    }
                }
            }
        }

        // 向下游追溯
        let mut dn_vis = vec![false; self.nodes.len()];
        while let Some(cur) = dn_q.pop_front() {
            if dn_vis[cur] {
                continue;
            }
            dn_vis[cur] = true;
            for (li, l) in self.links.iter().enumerate() {
                if l.source == cur {
                    link_on[li] = true;
                    if l.target < node_on.len() {
                        node_on[l.target] = true;
                        if !dn_vis[l.target] {
                            dn_q.push_back(l.target);
                        }
                    }
                }
            }
        }

        (node_on, link_on)
    }
}

/// 使用拓扑分层 + Barycenter 迭代交叉最小化求解桑基图几何布局。
pub fn solve_sankey(
    canvas_size: [f32; 2],
    nodes: &[SankeyNode],
    links: &[SankeyLink],
    node_width: f32,
    node_gap: f32,
    pal: &ChartPalette,
) -> SankeyLayout {
    let w = canvas_size[0].max(80.0);
    let h = canvas_size[1].max(80.0);
    let pad_x = 12.0;
    let pad_y = 14.0;
    let plot = PlotRect {
        x: pad_x,
        y: pad_y,
        width: (w - pad_x * 2.0).max(40.0),
        height: (h - pad_y * 2.0).max(40.0),
    };

    let n = nodes.len();
    if n == 0 {
        return SankeyLayout { canvas_size: [w, h], plot, layer_count: 0, nodes: Vec::new(), links: Vec::new() };
    }

    let valid_links: Vec<(usize, &SankeyLink)> = links
        .iter()
        .enumerate()
        .filter(|(_, l)| l.source < n && l.target < n && l.source != l.target && l.value.is_finite() && l.value > 0.0)
        .collect();

    // 1. 迭代深度优先遍历找出回边并按去掉回边后的无环图拓扑最长路径分层（回边仍参与后续流量统计与绘制）
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_deg = vec![0usize; n];
    for (vi, &(_, l)) in valid_links.iter().enumerate() {
        adj[l.source].push(vi);
        in_deg[l.target] += 1;
    }
    let mut dfs_state = vec![0u8; n]; // 0 = 未访问，1 = 在当前路径栈中，2 = 已完成
    let mut is_back_edge = vec![false; valid_links.len()];
    let mut post_order = Vec::with_capacity(n);
    let mut dfs_stack: Vec<(usize, usize)> = Vec::new();
    // 优先从入度为 0 的源节点出发，再覆盖纯环分量等剩余节点
    for pass in 0..2 {
        for start in 0..n {
            if dfs_state[start] != 0 || (pass == 0 && in_deg[start] != 0) {
                continue;
            }
            dfs_state[start] = 1;
            dfs_stack.push((start, 0));
            while let Some((u, edge_pos)) = dfs_stack.pop() {
                if edge_pos < adj[u].len() {
                    let vi = adj[u][edge_pos];
                    dfs_stack.push((u, edge_pos + 1));
                    let v = valid_links[vi].1.target;
                    match dfs_state[v] {
                        0 => {
                            dfs_state[v] = 1;
                            dfs_stack.push((v, 0));
                        }
                        1 => {
                            is_back_edge[vi] = true;
                        }
                        _ => {}
                    }
                } else {
                    dfs_state[u] = 2;
                    post_order.push(u);
                }
            }
        }
    }

    let mut layer = vec![0usize; n];
    for (i, nd) in nodes.iter().enumerate() {
        if let Some(l) = nd.layer {
            layer[i] = l;
        }
    }
    // 去掉回边后的图无环，逆后序即为其拓扑序，单遍松弛即可求得严格最长路径层号
    for &u in post_order.iter().rev() {
        for &vi in &adj[u] {
            if is_back_edge[vi] {
                continue;
            }
            let v = valid_links[vi].1.target;
            let next_layer = layer[u].saturating_add(1);
            if nodes[v].layer.is_none() && layer[v] < next_layer {
                layer[v] = next_layer;
            }
        }
    }
    let max_layer = layer.iter().copied().max().unwrap_or(0);
    // 将无出边的汇点对齐到最右侧列，增强流向终点对称美感
    let mut has_out = vec![false; n];
    for &(_, l) in &valid_links {
        has_out[l.source] = true;
    }
    for i in 0..n {
        if !has_out[i] && nodes[i].layer.is_none() && max_layer > 0 {
            layer[i] = max_layer;
        }
    }
    let layer_count = max_layer + 1;

    // 2. 统计各节点流入/流出汇总值
    let mut inflow = vec![0.0_f64; n];
    let mut outflow = vec![0.0_f64; n];
    for &(_, l) in &valid_links {
        outflow[l.source] += l.value;
        inflow[l.target] += l.value;
    }
    let node_val: Vec<f64> = (0..n).map(|i| inflow[i].max(outflow[i]).max(1e-6)).collect();

    // 3. 按列分组
    let mut cols: Vec<Vec<usize>> = vec![Vec::new(); layer_count];
    for i in 0..n {
        cols[layer[i]].push(i);
    }

    let nw = node_width.clamp(8.0, 28.0).round();
    let gap = node_gap.clamp(4.0, 28.0);

    // 计算全局统一缩放比例 ky（像素 / 单位流量），确保最拥挤列恰好落在 plot.height 内
    let mut ky = f64::INFINITY;
    for col in &cols {
        if col.is_empty() {
            continue;
        }
        let sum_v: f64 = col.iter().map(|&i| node_val[i]).sum();
        let avail_h = f64::from((plot.height - gap * (col.len().saturating_sub(1) as f32)).max(12.0));
        if sum_v > 1e-12 {
            ky = ky.min(avail_h / sum_v);
        }
    }
    if !ky.is_finite() || ky <= 0.0 {
        ky = 1.0;
    }

    let node_h: Vec<f32> = (0..n).map(|i| ((node_val[i] * ky) as f32).max(4.0)).collect();
    let mut node_y = vec![0.0_f32; n];

    // 辅助函数：将单列内节点按当前顺序紧密排布并居中
    let pack_col = |col: &[usize], node_y: &mut [f32]| {
        if col.is_empty() {
            return;
        }
        let total_h: f32 = col.iter().map(|&i| node_h[i]).sum::<f32>() + gap * (col.len().saturating_sub(1) as f32);
        let mut cur = plot.y + ((plot.height - total_h).max(0.0)) * 0.5;
        for &i in col {
            node_y[i] = cur;
            cur += node_h[i] + gap;
        }
    };

    for col in &cols {
        pack_col(col, &mut node_y);
    }

    // 4. Barycenter 往返迭代优化，最小化跨列交叉丝带
    for _ in 0..8 {
        // 前向扫描（左 → 右）
        for col in cols.iter_mut().skip(1) {
            let mut bary: Vec<(usize, f32)> = col
                .iter()
                .map(|&ni| {
                    let mut sum_w = 0.0_f64;
                    let mut sum_wy = 0.0_f64;
                    for &(_, l) in &valid_links {
                        if l.target == ni {
                            let cy = f64::from(node_y[l.source] + node_h[l.source] * 0.5);
                            sum_w += l.value;
                            sum_wy += l.value * cy;
                        }
                    }
                    let y = if sum_w > 1e-9 { (sum_wy / sum_w) as f32 } else { node_y[ni] + node_h[ni] * 0.5 };
                    (ni, y)
                })
                .collect();
            bary.sort_by(|a, b| a.1.total_cmp(&b.1));
            *col = bary.into_iter().map(|x| x.0).collect();
            pack_col(col, &mut node_y);
        }

        // 反向扫描（右 → 左）
        for c in (0..layer_count.saturating_sub(1)).rev() {
            let col = &mut cols[c];
            let mut bary: Vec<(usize, f32)> = col
                .iter()
                .map(|&ni| {
                    let mut sum_w = 0.0_f64;
                    let mut sum_wy = 0.0_f64;
                    for &(_, l) in &valid_links {
                        if l.source == ni {
                            let cy = f64::from(node_y[l.target] + node_h[l.target] * 0.5);
                            sum_w += l.value;
                            sum_wy += l.value * cy;
                        }
                    }
                    let y = if sum_w > 1e-9 { (sum_wy / sum_w) as f32 } else { node_y[ni] + node_h[ni] * 0.5 };
                    (ni, y)
                })
                .collect();
            bary.sort_by(|a, b| a.1.total_cmp(&b.1));
            *col = bary.into_iter().map(|x| x.0).collect();
            pack_col(col, &mut node_y);
        }
    }

    // 5. 生成节点布局
    let x_step = if layer_count > 1 { (plot.width - nw) / ((layer_count - 1) as f32) } else { 0.0 };
    let mut node_layouts = Vec::with_capacity(n);
    for (i, nd) in nodes.iter().enumerate() {
        let x = (plot.x + (layer[i] as f32) * x_step).round();
        let color = nd.color.unwrap_or_else(|| pal.color_at(i));
        node_layouts.push(SankeyNodeLayout {
            index: i,
            name: nd.name.clone(),
            layer: layer[i],
            value: inflow[i].max(outflow[i]),
            inflow: inflow[i],
            outflow: outflow[i],
            color,
            x,
            y: node_y[i],
            width: nw,
            height: node_h[i],
        });
    }

    // 6. 按目标/源 Y 顺序堆叠每条丝带的起止槽位，消除丝带自身扭绞并严格约束在节点高度内
    let mut out_links: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_links: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (vi, &(_, l)) in valid_links.iter().enumerate() {
        out_links[l.source].push(vi);
        in_links[l.target].push(vi);
    }
    let mut raw_thick = vec![1.5_f32; valid_links.len()];
    for (vi, &(_, l)) in valid_links.iter().enumerate() {
        raw_thick[vi] = ((l.value * ky) as f32).max(1.5);
    }
    let mut out_scale = vec![1.0_f32; n];
    let mut in_scale = vec![1.0_f32; n];
    for (ni, list) in out_links.iter().enumerate() {
        let total_t: f32 = list.iter().map(|&vi| raw_thick[vi]).sum();
        if total_t > node_h[ni] && total_t > 1e-3 {
            out_scale[ni] = node_h[ni] / total_t;
        }
    }
    for (ni, list) in in_links.iter().enumerate() {
        let total_t: f32 = list.iter().map(|&vi| raw_thick[vi]).sum();
        if total_t > node_h[ni] && total_t > 1e-3 {
            in_scale[ni] = node_h[ni] / total_t;
        }
    }
    let mut thick = vec![1.5_f32; valid_links.len()];
    for (vi, &(_, l)) in valid_links.iter().enumerate() {
        thick[vi] = (raw_thick[vi] * out_scale[l.source].min(in_scale[l.target])).max(0.75);
    }

    let mut src_y = vec![0.0_f32; valid_links.len()];
    let mut dst_y = vec![0.0_f32; valid_links.len()];

    for (ni, list) in out_links.iter_mut().enumerate() {
        list.sort_by(|&a, &b| {
            let ta = valid_links[a].1.target;
            let tb = valid_links[b].1.target;
            node_y[ta].total_cmp(&node_y[tb])
        });
        let mut cursor = node_y[ni];
        for &vi in list.iter() {
            let th = thick[vi];
            src_y[vi] = cursor + th * 0.5;
            cursor += th;
        }
    }

    for (ni, list) in in_links.iter_mut().enumerate() {
        list.sort_by(|&a, &b| {
            let sa = valid_links[a].1.source;
            let sb = valid_links[b].1.source;
            node_y[sa].total_cmp(&node_y[sb])
        });
        let mut cursor = node_y[ni];
        for &vi in list.iter() {
            let th = thick[vi];
            dst_y[vi] = cursor + th * 0.5;
            cursor += th;
        }
    }

    let mut link_layouts = Vec::with_capacity(valid_links.len());
    for (vi, &(orig_idx, l)) in valid_links.iter().enumerate() {
        let sn = &node_layouts[l.source];
        let tn = &node_layouts[l.target];
        let sc = l.color.unwrap_or(sn.color);
        let tc = l.color.unwrap_or(tn.color);
        link_layouts.push(SankeyLinkLayout {
            index: orig_idx,
            source: l.source,
            target: l.target,
            value: l.value,
            source_color: sc,
            target_color: tc,
            x0: sn.x + sn.width,
            x1: tn.x,
            y0: src_y[vi],
            y1: dst_y[vi],
            thickness: thick[vi],
        });
    }

    SankeyLayout { canvas_size: [w, h], plot, layer_count, nodes: node_layouts, links: link_layouts }
}

/// 按节点左右实际流向衔接情况推导独立四角圆角 `[tl, tr, br, bl]`：
/// 有流入的左缘与有流出的右缘保持平直贴合丝带，彻底消除大圆角与丝带端面之间的缝隙；
/// 无流向衔接的自由外侧保留主题圆角。
#[inline]
fn sankey_node_radii(node: &SankeyNodeLayout, nh: f32, pal: &ChartPalette) -> [f32; 4] {
    if pal.bar_radius <= 0.0 {
        return [0.0; 4];
    }
    let max_r = pal.bar_radius.min(node.width * 0.48).min(nh * 0.45);
    let r_left = if node.inflow > 0.0 { 0.0 } else { max_r };
    let r_right = if node.outflow > 0.0 { 0.0 } else { max_r };
    [r_left, r_right, r_right, r_left]
}

fn rounded_rect_svg_d(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> String {
    let max_r = (w.min(h) * 0.5).max(0.0);
    let [tl, tr, br, bl] = radii.map(|r| r.clamp(0.0, max_r));
    let x1 = x + w;
    let y1 = y + h;
    let mut d = format!("M{:.2},{:.2} L{:.2},{:.2}", x + tl, y, x1 - tr, y);
    if tr > 0.0 {
        d.push_str(&format!(" A{tr:.2},{tr:.2} 0 0 1 {:.2},{:.2}", x1, y + tr));
    }
    d.push_str(&format!(" L{:.2},{:.2}", x1, y1 - br));
    if br > 0.0 {
        d.push_str(&format!(" A{br:.2},{br:.2} 0 0 1 {:.2},{:.2}", x1 - br, y1));
    }
    d.push_str(&format!(" L{:.2},{:.2}", x + bl, y1));
    if bl > 0.0 {
        d.push_str(&format!(" A{bl:.2},{bl:.2} 0 0 1 {:.2},{:.2}", x, y1 - bl));
    }
    d.push_str(&format!(" L{:.2},{:.2}", x, y + tl));
    if tl > 0.0 {
        d.push_str(&format!(" A{tl:.2},{tl:.2} 0 0 1 {:.2},{:.2}", x + tl, y));
    }
    d.push_str(" Z");
    d
}

/// 将桑基图快照导出为纯矢量 SVG 文档字符串。
pub fn export_sankey_svg(layout: &SankeyLayout, unit: &str, pal: &ChartPalette) -> String {
    let [w, h] = layout.canvas_size;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));

    for l in &layout.links {
        let half = (l.thickness * 0.5).max(0.75);
        let mx = (l.x0 + l.x1) * 0.5;
        let d = format!(
            "M{:.2},{:.2} C{:.2},{:.2} {:.2},{:.2} {:.2},{:.2} L{:.2},{:.2} C{:.2},{:.2} {:.2},{:.2} {:.2},{:.2} Z",
            l.x0,
            l.y0 - half,
            mx,
            l.y0 - half,
            mx,
            l.y1 - half,
            l.x1,
            l.y1 - half,
            l.x1,
            l.y1 + half,
            mx,
            l.y1 + half,
            mx,
            l.y0 + half,
            l.x0,
            l.y0 + half,
        );
        svg.path(&d, Some(l.source_color.with_alpha(0.36)), None);
    }

    let last_layer = layout.layer_count.saturating_sub(1);
    for n in &layout.nodes {
        let radii = sankey_node_radii(n, n.height, pal);
        if radii.iter().any(|&v| v > 0.25) {
            let d = rounded_rect_svg_d(n.x, n.y, n.width, n.height, radii);
            svg.path(&d, Some(n.color), None);
        } else {
            svg.fill_rect(n.x, n.y, n.width, n.height, 0.0, n.color);
        }
        let is_right = n.layer == last_layer && last_layer > 0;
        let lx = if is_right { n.x - 8.0 } else { n.x + n.width + 8.0 };
        let anchor = if is_right { "end" } else { "start" };
        let lbl = format!("{} ({}{})", n.name, format_compact_number(n.value), unit);
        svg.text(lx, n.y + n.height * 0.5, &lbl, pal.tick_font_size, 500, pal.text, anchor);
    }

    svg.finish()
}

/// 创建桑基图构建器。
pub fn sankey_chart(nodes: impl IntoIterator<Item = SankeyNode>, links: impl IntoSankeyLinks) -> SankeyChart {
    SankeyChart::new(nodes, links)
}

/// 桑基图组件：用于能源流向、用户转化路径、资金分配与多阶段流量追踪可视化。
pub struct SankeyChart {
    nodes: Vec<SankeyNode>,
    source: SankeyLinkSource,
    title: Option<String>,
    subtitle: Option<String>,
    unit: String,
    node_width: f32,
    node_gap: f32,
    link_opacity: f32,
    show_labels: bool,
    state: Option<SankeyState>,
    palette: Option<ChartPalette>,
    animated: bool,
    interactive: bool,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<SankeyOverlayDrawFn>,
    on_node_click: Option<SankeyNodeClickFn>,
    root_style: Style,
    tooltip_style: Style,
    empty_text: String,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl SankeyChart {
    /// 创建桑基图构建器。
    pub fn new(nodes: impl IntoIterator<Item = SankeyNode>, links: impl IntoSankeyLinks) -> Self {
        Self {
            nodes: nodes.into_iter().collect(),
            source: links.into_sankey_links(),
            title: None,
            subtitle: None,
            unit: String::new(),
            node_width: 14.0,
            node_gap: 12.0,
            link_opacity: 0.36,
            show_labels: true,
            state: None,
            palette: None,
            animated: true,
            interactive: true,
            tooltip_view: None,
            overlay_draw: None,
            on_node_click: None,
            root_style: Style::new(),
            tooltip_style: Style::new(),
            empty_text: "暂无流向数据".to_owned(),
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

    /// 设置流量数值统一单位后缀（如 `"万"`、`"GWh"`、`"人"`）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 设置节点柱宽度（默认 `14.0`）。
    pub fn node_width(mut self, px: f32) -> Self {
        self.node_width = px.clamp(8.0, 28.0);
        self
    }

    /// 设置同列节点最小竖向间距（默认 `12.0`）。
    pub fn node_gap(mut self, px: f32) -> Self {
        self.node_gap = px.clamp(4.0, 28.0);
        self
    }

    /// 设置常态流向丝带不透明度（默认 `0.36`）。
    pub fn link_opacity(mut self, opacity: f32) -> Self {
        self.link_opacity = opacity.clamp(0.12, 0.85);
        self
    }

    /// 开关节点名称标签（默认开启）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 绑定外部无头 [`SankeyState`]。
    pub fn state(mut self, state: SankeyState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关 120Hz 左→右流畅展开与路径高亮过渡动效（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 开关指针与键盘交互（默认开启）。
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
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &SankeyLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 节点点击回调。
    pub fn on_node_click(mut self, f: impl Fn(usize, &SankeyNodeLayout) + 'static) -> Self {
        self.on_node_click = Some(Rc::new(f));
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

    /// 构建桑基图元素树。
    pub fn build(self) -> Element {
        let SankeyChart {
            nodes,
            source,
            title,
            subtitle,
            unit,
            node_width,
            node_gap,
            link_opacity,
            show_labels,
            state,
            palette: custom_palette,
            animated,
            interactive,
            tooltip_view,
            overlay_draw,
            on_node_click,
            root_style,
            tooltip_style,
            empty_text,
            aria_label,
            after,
        } = self;

        let state = state.unwrap_or_default();
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 520.0, height: 280.0 });
        let pointer_pos = signal([0.0_f32, 0.0]);
        let nodes_rc = Rc::new(nodes);
        let unit_rc = Rc::new(unit);

        let pal_memo = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));
        let links_memo = memo(move || source());
        let nodes_for_layout = Rc::clone(&nodes_rc);
        let layout_memo = memo(move || {
            let links = links_memo.get();
            let b = stage_bounds.get();
            let sz = [b.width.max(120.0), b.height.max(120.0)];
            let pal = pal_memo.get();
            solve_sankey(sz, &nodes_for_layout, &links, node_width, node_gap, &pal)
        });

        let intro = MountIntro::new(animated, 640);
        let anim_loop = AnimLoop::new(animated);
        let focus_blend = Rc::new(RefCell::new((0.0_f32, clock_secs())));

        {
            let anim_loop = anim_loop.clone();
            let focus_blend = Rc::clone(&focus_blend);
            effect(move || {
                let _ = state.hovered_node();
                let _ = state.hovered_link();
                let _ = state.selected_node();
                if !anim_loop.is_running() {
                    focus_blend.borrow_mut().1 = clock_secs();
                }
                let fb = Rc::clone(&focus_blend);
                let enabled = anim_loop.is_enabled();
                anim_loop.ensure_running(move || {
                    let now = clock_secs();
                    let has_focus = untracked(|| {
                        state.hovered_node().is_some()
                            || state.hovered_link().is_some()
                            || state.selected_node().is_some()
                    });
                    let tgt = if has_focus { 1.0_f32 } else { 0.0_f32 };
                    let mut st = fb.borrow_mut();
                    let dt = (now - st.1).clamp(0.0, 0.05) as f32;
                    st.1 = now;
                    if !enabled {
                        st.0 = tgt;
                        return false;
                    }
                    let (next, moving) = exp_approach(st.0, tgt, dt, 0.045, 0.002);
                    st.0 = next;
                    moving
                });
            });
        }

        let unit_svg = Rc::clone(&unit_rc);
        state.set_exporter(Rc::new(move || {
            untracked(|| {
                let layout = layout_memo.get();
                let pal = pal_memo.get();
                export_sankey_svg(&layout, &unit_svg, &pal)
            })
        }));

        let intro_draw = intro.clone();
        let anim_loop_draw = anim_loop.clone();
        let focus_blend_draw = Rc::clone(&focus_blend);
        let nodes_draw = Rc::clone(&nodes_rc);
        let unit_draw = Rc::clone(&unit_rc);
        let overlay_draw_c = overlay_draw.clone();
        let sankey_canvas = canvas(move |cx: &mut Canvas| {
            let _tick = anim_loop_draw.subscribe();
            let sz = cx.size();
            if sz[0] <= 2.0 || sz[1] <= 2.0 {
                return;
            }
            let links = links_memo.get();
            let pal = pal_memo.get();
            let layout = solve_sankey(sz, &nodes_draw, &links, node_width, node_gap, &pal);
            if layout.nodes.is_empty() {
                return;
            }

            let raw_t = intro_draw.raw();
            let reveal_t = ease_out_quart(raw_t);
            let node_t = ease_out_cubic(raw_t);
            let active_focus = state
                .hovered_link()
                .map(SankeyHit::Link)
                .or_else(|| state.hovered_node().map(SankeyHit::Node))
                .or_else(|| state.selected_node().map(SankeyHit::Node));
            let traced = active_focus.map(|f| layout.trace_path(f));
            let blend = focus_blend_draw.borrow().0;

            // 第 1 遍：从左到右展开三次贝塞尔双色渐变流向丝带
            cx.save();
            let clip_w = layout.plot.width * reveal_t + 2.0;
            cx.clip_rect(layout.plot.x - 1.0, 0.0, clip_w, sz[1]);
            for (li, l) in layout.links.iter().enumerate() {
                let path = l.ribbon_path();
                let is_direct = state.hovered_link() == Some(li);
                let alpha = match &traced {
                    Some((_, link_on)) => {
                        let tgt_a = if is_direct {
                            (link_opacity + 0.36).min(0.84)
                        } else if link_on.get(li).copied().unwrap_or(false) {
                            (link_opacity + 0.24).min(0.74)
                        } else {
                            0.08
                        };
                        link_opacity + (tgt_a - link_opacity) * blend
                    }
                    None => link_opacity,
                };
                let grad = Gradient::linear(
                    deg(90.0),
                    [(0.0, l.source_color.with_alpha(alpha)), (1.0, l.target_color.with_alpha(alpha))],
                );
                cx.fill_path(&path, grad);
            }
            cx.restore();

            // 第 2 遍：绘制与流向平直衔接、自由外侧圆角的节点柱头与自适应位置标签
            let last_layer = layout.layer_count.saturating_sub(1);
            let label_fade = ((raw_t - 0.35) / 0.65).clamp(0.0, 1.0);

            for n in &layout.nodes {
                let layer_ratio = if last_layer > 0 { (n.layer as f32) / (last_layer as f32) } else { 0.0 };
                let local_n = ease_out_cubic(((node_t - layer_ratio * 0.28) / 0.72).clamp(0.0, 1.0));
                if local_n <= 0.01 {
                    continue;
                }
                let node_alpha = match &traced {
                    Some((node_on, _)) => {
                        let on = node_on.get(n.index).copied().unwrap_or(false);
                        let tgt = if on { 1.0 } else { 0.26 };
                        1.0 + (tgt - 1.0) * blend
                    }
                    None => 1.0,
                };
                let nh = (n.height * local_n).max(2.0);
                let ny = n.y + (n.height - nh) * 0.5;
                let radii = sankey_node_radii(n, nh, &pal);
                if radii.iter().any(|&v| v > 0.25) {
                    let path = rounded_bar_path(n.x, ny, n.width, nh, radii);
                    cx.fill_path(&path, n.color.with_alpha(node_alpha));
                } else {
                    cx.fill_rect(n.x, ny, n.width, nh, n.color.with_alpha(node_alpha));
                }

                if show_labels && label_fade > 0.01 {
                    let is_right_edge = n.layer == last_layer && last_layer > 0;
                    let lx = if is_right_edge { n.x - 8.0 } else { n.x + n.width + 8.0 };
                    let align_h = if is_right_edge { Align::End } else { Align::Start };
                    let lbl_alpha = node_alpha.max(0.32) * label_fade;
                    let name_style = CanvasTextStyle::new(pal.tick_font_size)
                        .color(pal.text.with_alpha(lbl_alpha))
                        .font_weight(600.0)
                        .align(align_h, Align::Center);
                    let val_txt = format!("{}{}", format_compact_number(n.value), unit_draw.as_str());
                    if n.height >= 28.0 {
                        let sub_style = CanvasTextStyle::new((pal.tick_font_size - 1.0).max(9.5))
                            .color(pal.text.with_alpha(lbl_alpha * 0.78))
                            .font_weight(500.0)
                            .align(align_h, Align::Center);
                        cx.text(lx, n.y + n.height * 0.5 - 6.5, n.name.as_str(), &name_style);
                        cx.text(lx, n.y + n.height * 0.5 + 7.5, val_txt, &sub_style);
                    } else {
                        let combined = format!("{} · {val_txt}", n.name);
                        cx.text(lx, n.y + n.height * 0.5, combined, &name_style);
                    }
                }
            }

            if let Some(draw) = &overlay_draw_c {
                draw(cx, &layout);
            }
        })
        .name("charts:sankey-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true);

        let unit_tip = Rc::clone(&unit_rc);
        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive {
                    return None;
                }
                let layout = layout_memo.get();
                let p = pointer_pos.get();

                if let Some(li) = state.hovered_link()
                    && let Some(l) = layout.links.get(li)
                {
                    let sn = layout.nodes.get(l.source)?;
                    let tn = layout.nodes.get(l.target)?;
                    let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { l.mid_point() };
                    let out_pct = if sn.outflow > 1e-9 { (l.value / sn.outflow) * 100.0 } else { 0.0 };
                    let in_pct = if tn.inflow > 1e-9 { (l.value / tn.inflow) * 100.0 } else { 0.0 };
                    return Some(ChartHover {
                        title: format!("{} → {}", sn.name, tn.name),
                        x_value: li as f64,
                        anchor,
                        items: vec![
                            ChartHoverItem {
                                series_index: li,
                                name: "流向流量".to_owned(),
                                color: l.source_color,
                                value: l.value,
                                formatted_value: format!("{}{}", format_precise_number(l.value), unit_tip.as_str()),
                                point: l.mid_point(),
                                point_label: None,
                            },
                            ChartHoverItem {
                                series_index: li,
                                name: format!("占「{}」流出", sn.name),
                                color: sn.color,
                                value: out_pct,
                                formatted_value: format!("{out_pct:.1}%"),
                                point: l.mid_point(),
                                point_label: None,
                            },
                            ChartHoverItem {
                                series_index: li,
                                name: format!("占「{}」流入", tn.name),
                                color: tn.color,
                                value: in_pct,
                                formatted_value: format!("{in_pct:.1}%"),
                                point: l.mid_point(),
                                point_label: None,
                            },
                        ],
                    });
                }

                if let Some(ni) = state.hovered_node()
                    && let Some(n) = layout.nodes.get(ni)
                {
                    let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { n.center() };
                    let mut items = vec![ChartHoverItem {
                        series_index: ni,
                        name: "节点规模".to_owned(),
                        color: n.color,
                        value: n.value,
                        formatted_value: format!("{}{}", format_precise_number(n.value), unit_tip.as_str()),
                        point: n.center(),
                        point_label: None,
                    }];
                    if n.inflow > 0.0 {
                        items.push(ChartHoverItem {
                            series_index: ni,
                            name: "总流入".to_owned(),
                            color: n.color,
                            value: n.inflow,
                            formatted_value: format!("{}{}", format_precise_number(n.inflow), unit_tip.as_str()),
                            point: n.center(),
                            point_label: None,
                        });
                    }
                    if n.outflow > 0.0 {
                        items.push(ChartHoverItem {
                            series_index: ni,
                            name: "总流出".to_owned(),
                            color: n.color,
                            value: n.outflow,
                            formatted_value: format!("{}{}", format_precise_number(n.outflow), unit_tip.as_str()),
                            point: n.center(),
                            point_label: None,
                        });
                    }
                    return Some(ChartHover {
                        title: n.name.clone(),
                        x_value: ni as f64,
                        anchor,
                        items,
                    });
                }
                None
            },
            move || {
                let b = stage_bounds.get();
                [b.width, b.height]
            },
            tooltip_style,
            tooltip_view,
            animated,
        );

        let has_data = memo(move || !layout_memo.with(|l| l.nodes.is_empty()));
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:sankey-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let intro_mount = intro.clone();
        let on_click_c = on_node_click.clone();
        let a11y_title = aria_label.or_else(|| title.clone()).unwrap_or_else(|| "桑基图".to_owned());

        let stage = rect()
            .name("charts:sankey-stage")
            .grow(1)
            .min_width(220)
            .min_height(180)
            .report_bounds(stage_bounds)
            .focusable(interactive)
            .cursor(if interactive { Cursor::Pointer } else { Cursor::Default })
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .on_mount(move || intro_mount.start())
            .on_pointer_move(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set_if_changed(ev.position);
                let layout = layout_memo.get_untracked();
                match layout.hit_test(ev.position) {
                    Some(SankeyHit::Node(ni)) => state.set_hovered_node(Some(ni)),
                    Some(SankeyHit::Link(li)) => state.set_hovered_link(Some(li)),
                    None => state.clear_hover(),
                }
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                pointer_pos.set_if_changed([0.0, 0.0]);
                state.clear_hover();
            })
            .on_pointer_down(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if let Some(SankeyHit::Node(ni)) = layout.hit_test(ev.position) {
                    state.toggle_selected_node(ni);
                    if let Some(cb) = &on_click_c
                        && let Some(nd) = layout.nodes.get(ni)
                    {
                        cb(ni, nd);
                    }
                } else {
                    state.set_selected_node(None);
                }
            })
            .on_key_down(move |ev: &KeyEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if layout.nodes.is_empty() {
                    return;
                }
                let cur = state.hovered_node();
                match &ev.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = cur.map_or(0, |i| (i + 1) % layout.nodes.len());
                        state.set_hovered_node(Some(next));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let prev = match cur {
                            Some(0) | None => layout.nodes.len() - 1,
                            Some(i) => i - 1,
                        };
                        state.set_hovered_node(Some(prev));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        if let Some(ni) = cur {
                            state.toggle_selected_node(ni);
                            ev.stop_propagation();
                        }
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.clear_hover();
                        state.set_selected_node(None);
                        ev.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(sankey_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        let mut root = column().name("charts:sankey-root").style(&parts::ROOT.style()).style(&root_style);
        if title.is_some() || subtitle.is_some() {
            let mut hdr = column().style(&parts::HEADER.style());
            if let Some(t) = title {
                hdr = hdr.child(text(t).style(&parts::TITLE.style()));
            }
            if let Some(sub) = subtitle {
                hdr = hdr.child(text(sub).style(&parts::SUBTITLE.style()));
            }
            root = root.child(hdr);
        }
        root = root.child(stage);
        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for SankeyChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for SankeyChart {
    fn into_element(self) -> Element {
        self.build()
    }
}
