//! 图表无头交互状态与多图联动句柄（第 3 层无界面内核）。
//!
//! [`ChartState`]、[`ChartSync`] 与 [`PieState`] 均与具体默认视图解耦，
//! 开发者既可直接传给内置图表查看器，也可基于它们完全自绘外框、图例与交互浮层。

use std::collections::BTreeSet;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{StoredValue, signal, stored_value};

/// 内部矢量 SVG 导出器闭包。
pub(crate) type ExportFn = Rc<dyn Fn() -> String>;

/// 悬停浮卡中单条系列的读数快照。
#[derive(Clone, Debug, PartialEq)]
pub struct ChartHoverItem {
    /// 系列在图表中的索引。
    pub series_index: usize,
    /// 系列名称。
    pub name: String,
    /// 系列渲染颜色。
    pub color: Color,
    /// 原始数据纵坐标值。
    pub value: f64,
    /// 已格式化的展示文本（含单位）。
    pub formatted_value: String,
    /// 该数据点在画布上的逻辑像素坐标 `[x, y]`。
    pub point: [f32; 2],
    /// 可选单点自定义标签。
    pub point_label: Option<String>,
}

/// 直角坐标系图表的当前悬停 / 键盘聚焦命中快照。
#[derive(Clone, Debug, PartialEq)]
pub struct ChartHover {
    /// 浮卡标题（当前 X 类目名、格式化时间或数值）。
    pub title: String,
    /// 当前主轴数据坐标（类目序号或连续 X 值）。
    pub x_value: f64,
    /// 十字准星锚点在画布中的逻辑像素坐标 `[x, y]`。
    pub anchor: [f32; 2],
    /// 当前命中的各系列读数。
    pub items: Vec<ChartHoverItem>,
}

/// 多张图表的联动同步句柄（廉价克隆）。
/// 将同一个 `ChartSync` 传给多张 [`Chart`](crate::Chart) 后，任意一张图上的十字准星与 X 轴缩放/平移都会实时同步到其余图表。
#[derive(Clone, Copy)]
pub struct ChartSync {
    zoom: Signal<[f64; 2]>,
    cursor_x: Signal<Option<f64>>,
}

impl Default for ChartSync {
    fn default() -> Self {
        Self::new()
    }
}

impl ChartSync {
    /// 创建新的多图联动同步句柄（默认完整范围 `[0.0, 1.0]`、无十字准星）。
    pub fn new() -> Self {
        Self { zoom: signal([0.0, 1.0]), cursor_x: signal(None) }
    }

    /// 读取当前共享的归一化缩放窗口 `[start, end]`（范围 `0.0..=1.0`，响应式）。
    pub fn zoom(&self) -> [f64; 2] {
        self.zoom.get()
    }

    /// 设置共享缩放窗口（自动钳制最小窗宽 `0.02`）。
    pub fn set_zoom(&self, start: f64, end: f64) {
        let clamped = clamp_zoom(start, end);
        self.zoom.set_if_changed(clamped);
    }

    /// 重置共享缩放窗口为完整范围 `[0.0, 1.0]`。
    pub fn reset_zoom(&self) {
        self.set_zoom(0.0, 1.0);
    }

    /// 读取当前共享的十字准星数据 X 值（响应式）。
    pub fn cursor_x(&self) -> Option<f64> {
        self.cursor_x.get()
    }

    /// 更新共享的十字准星数据 X 值。
    pub fn set_cursor_x(&self, x: Option<f64>) {
        self.cursor_x.set_if_changed(x);
    }
}

/// 直角坐标系图表的无头交互状态（可跨多处视图共享与编程式控制）。
#[derive(Clone, Copy)]
pub struct ChartState {
    hidden: Signal<BTreeSet<usize>>,
    emphasized: Signal<Option<usize>>,
    zoom: Signal<[f64; 2]>,
    hover: Signal<Option<ChartHover>>,
    brush: Signal<Option<[f32; 2]>>,
    keyboard_index: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
    sync: Option<ChartSync>,
}

impl Default for ChartState {
    fn default() -> Self {
        Self::new()
    }
}

impl ChartState {
    /// 创建独立的直角坐标系无头状态。
    pub fn new() -> Self {
        Self {
            hidden: signal(BTreeSet::new()),
            emphasized: signal(None),
            zoom: signal([0.0, 1.0]),
            hover: signal(None),
            brush: signal(None),
            keyboard_index: signal(None),
            exporter: stored_value(None),
            sync: None,
        }
    }

    /// 创建接入多图联动 [`ChartSync`] 的直角坐标系无头状态。
    pub fn with_sync(sync: ChartSync) -> Self {
        Self {
            hidden: signal(BTreeSet::new()),
            emphasized: signal(None),
            zoom: sync.zoom,
            hover: signal(None),
            brush: signal(None),
            keyboard_index: signal(None),
            exporter: stored_value(None),
            sync: Some(sync),
        }
    }

    /// 返回关联的多图联动句柄（若有）。
    pub fn sync(&self) -> Option<ChartSync> {
        self.sync
    }

    /// 查询第 `index` 条系列当前是否可见（响应式）。
    pub fn is_series_visible(&self, index: usize) -> bool {
        self.hidden.with(|set| !set.contains(&index))
    }

    /// 获取全部系列的可见性布尔向量（响应式）。
    pub fn visibility_vec(&self, count: usize) -> Vec<bool> {
        self.hidden.with(|set| (0..count).map(|i| !set.contains(&i)).collect())
    }

    /// 切换第 `index` 条系列的显隐状态。
    pub fn toggle_series(&self, index: usize) {
        self.hidden.update(|set| {
            if !set.remove(&index) {
                set.insert(index);
            }
        });
    }

    /// 显式设置第 `index` 条系列的显隐状态。
    pub fn set_series_visible(&self, index: usize, visible: bool) {
        self.hidden.update(|set| {
            if visible {
                set.remove(&index);
            } else {
                set.insert(index);
            }
        });
    }

    /// 恢复显示全部系列。
    pub fn show_all_series(&self) {
        self.hidden.update(BTreeSet::clear);
    }

    /// 读取当前高亮强调的系列索引（悬停图例或系列时生效，其余系列自动柔化淡出，响应式）。
    pub fn emphasized_series(&self) -> Option<usize> {
        self.emphasized.get()
    }

    /// 设置当前高亮强调的系列索引。
    pub fn set_emphasized_series(&self, index: Option<usize>) {
        self.emphasized.set_if_changed(index);
    }

    /// 读取当前归一化缩放窗口 `[start, end]`（响应式）。
    pub fn zoom(&self) -> [f64; 2] {
        self.zoom.get()
    }

    /// 非响应式读取当前缩放窗口。
    pub fn zoom_untracked(&self) -> [f64; 2] {
        self.zoom.get_untracked()
    }

    /// 设置归一化缩放窗口（自动钳制合法范围与最小窗宽 `0.02`）。
    pub fn set_zoom(&self, start: f64, end: f64) {
        let clamped = clamp_zoom(start, end);
        self.zoom.set_if_changed(clamped);
    }

    /// 以光标在当前可视窗内的比例 `anchor_ratio`（`0.0..=1.0`）为中心缩放；`factor < 1.0` 为放大，`factor > 1.0` 为缩小。
    pub fn zoom_around(&self, anchor_ratio: f64, factor: f64) {
        let [lo, hi] = self.zoom_untracked();
        let span = (hi - lo).max(MIN_ZOOM_SPAN);
        let anchor = lo + span * anchor_ratio.clamp(0.0, 1.0);
        let next_span = (span * factor).clamp(MIN_ZOOM_SPAN, 1.0);
        let mut next_lo = anchor - next_span * anchor_ratio.clamp(0.0, 1.0);
        let mut next_hi = next_lo + next_span;
        if next_lo < 0.0 {
            next_hi = (next_hi - next_lo).min(1.0);
            next_lo = 0.0;
        }
        if next_hi > 1.0 {
            next_lo = (next_lo - (next_hi - 1.0)).max(0.0);
            next_hi = 1.0;
        }
        self.set_zoom(next_lo, next_hi);
    }

    /// 按归一化步长平移当前缩放窗口（保持窗口宽度不变）。
    pub fn pan(&self, delta_ratio: f64) {
        let [lo, hi] = self.zoom_untracked();
        let span = hi - lo;
        if span >= 0.9999 {
            return;
        }
        let mut next_lo = lo + delta_ratio;
        let mut next_hi = hi + delta_ratio;
        if next_lo < 0.0 {
            next_lo = 0.0;
            next_hi = span;
        } else if next_hi > 1.0 {
            next_hi = 1.0;
            next_lo = (1.0 - span).max(0.0);
        }
        self.set_zoom(next_lo, next_hi);
    }

    /// 重置缩放窗口回完整数据范围 `[0.0, 1.0]`。
    pub fn reset_zoom(&self) {
        self.set_zoom(0.0, 1.0);
    }

    /// 当前是否处于已缩放（非全景）状态。
    pub fn is_zoomed(&self) -> bool {
        let [lo, hi] = self.zoom();
        lo > 1e-4 || hi < 1.0 - 1e-4
    }

    /// 读取当前悬停 / 键盘聚焦的命中快照（响应式）。
    pub fn hover(&self) -> Option<ChartHover> {
        self.hover.get()
    }

    /// 更新当前悬停快照（若绑定了 [`ChartSync`]，同时广播十字准星 X 坐标）。
    pub fn set_hover(&self, hover: Option<ChartHover>) {
        if let Some(sync) = self.sync {
            sync.set_cursor_x(hover.as_ref().map(|h| h.x_value));
        }
        self.hover.set(hover);
    }

    /// 清除悬停与联动十字准星。
    pub fn clear_hover(&self) {
        self.set_hover(None);
    }

    /// 读取当前键盘导航停留的数据点索引（响应式）。
    pub fn keyboard_index(&self) -> Option<usize> {
        self.keyboard_index.get()
    }

    /// 设置键盘导航数据点索引。
    pub fn set_keyboard_index(&self, idx: Option<usize>) {
        self.keyboard_index.set_if_changed(idx);
    }

    /// 读取当前框选拖拽中的局部像素区间 `[x_start, x_end]`（响应式）。
    pub(crate) fn brush_pixels(&self) -> Option<[f32; 2]> {
        self.brush.get()
    }

    /// 更新当前框选拖拽区间。
    pub(crate) fn set_brush_pixels(&self, range: Option<[f32; 2]>) {
        self.brush.set_if_changed(range);
    }

    /// 登记当前挂载图表的 SVG 矢量导出闭包。
    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前图表最新帧的标准矢量 SVG 文档字符串（可直接写入 `.svg` 文件或复制到剪贴板）。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 饼图 / 环形图的无头交互状态。
#[derive(Clone, Copy)]
pub struct PieState {
    hidden: Signal<BTreeSet<usize>>,
    hovered: Signal<Option<usize>>,
    selected: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for PieState {
    fn default() -> Self {
        Self::new()
    }
}

impl PieState {
    /// 创建饼/环形图无头状态。
    pub fn new() -> Self {
        Self {
            hidden: signal(BTreeSet::new()),
            hovered: signal(None),
            selected: signal(None),
            exporter: stored_value(None),
        }
    }

    /// 查询第 `index` 个切片是否可见（响应式）。
    pub fn is_slice_visible(&self, index: usize) -> bool {
        self.hidden.with(|s| !s.contains(&index))
    }

    /// 获取全部切片可见性向量（响应式）。
    pub fn visibility_vec(&self, count: usize) -> Vec<bool> {
        self.hidden.with(|s| (0..count).map(|i| !s.contains(&i)).collect())
    }

    /// 切换切片显隐。
    pub fn toggle_slice(&self, index: usize) {
        self.hidden.update(|s| {
            if !s.remove(&index) {
                s.insert(index);
            }
        });
    }

    /// 当前悬停的切片索引（响应式）。
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// 设置当前悬停切片索引。
    pub fn set_hovered(&self, index: Option<usize>) {
        self.hovered.set_if_changed(index);
    }

    /// 当前选中的切片索引（点击切片后保持突出，响应式）。
    pub fn selected(&self) -> Option<usize> {
        self.selected.get()
    }

    /// 切换选中切片。
    pub fn toggle_selected(&self, index: usize) {
        let cur = self.selected.get_untracked();
        let next = if cur == Some(index) { None } else { Some(index) };
        self.selected.set(next);
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前饼/环形图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 雷达图的无头交互状态（支持多系列显隐、悬停强调、聚焦维度轴与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct RadarState {
    hidden: Signal<BTreeSet<usize>>,
    emphasized: Signal<Option<usize>>,
    hovered_axis: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for RadarState {
    fn default() -> Self {
        Self::new()
    }
}

impl RadarState {
    /// 创建雷达图无头状态。
    pub fn new() -> Self {
        Self {
            hidden: signal(BTreeSet::new()),
            emphasized: signal(None),
            hovered_axis: signal(None),
            exporter: stored_value(None),
        }
    }

    /// 查询第 `index` 条雷达系列是否可见（响应式）。
    pub fn is_series_visible(&self, index: usize) -> bool {
        self.hidden.with(|s| !s.contains(&index))
    }

    /// 获取全部系列可见性向量（响应式）。
    pub fn visibility_vec(&self, count: usize) -> Vec<bool> {
        self.hidden.with(|s| (0..count).map(|i| !s.contains(&i)).collect())
    }

    /// 切换系列显隐。
    pub fn toggle_series(&self, index: usize) {
        self.hidden.update(|s| {
            if !s.remove(&index) {
                s.insert(index);
            }
        });
    }

    /// 当前高亮强调的系列索引（响应式）。
    pub fn emphasized_series(&self) -> Option<usize> {
        self.emphasized.get()
    }

    /// 设置当前高亮强调的系列索引。
    pub fn set_emphasized_series(&self, index: Option<usize>) {
        self.emphasized.set_if_changed(index);
    }

    /// 当前指针/键盘聚焦的指标维度索引（响应式）。
    pub fn hovered_axis(&self) -> Option<usize> {
        self.hovered_axis.get()
    }

    /// 设置聚焦指标维度索引。
    pub fn set_hovered_axis(&self, axis: Option<usize>) {
        self.hovered_axis.set_if_changed(axis);
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前雷达图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 热力图的无头交互状态（支持单元悬停、选中、色阶条区间高亮过滤与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct HeatmapState {
    hovered: Signal<Option<(usize, usize)>>,
    selected: Signal<Option<(usize, usize)>>,
    highlight_ratio: Signal<Option<f32>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for HeatmapState {
    fn default() -> Self {
        Self::new()
    }
}

impl HeatmapState {
    /// 创建热力图无头状态。
    pub fn new() -> Self {
        Self {
            hovered: signal(None),
            selected: signal(None),
            highlight_ratio: signal(None),
            exporter: stored_value(None),
        }
    }

    /// 当前悬停单元 `(col, row)`（响应式）。
    pub fn hovered(&self) -> Option<(usize, usize)> {
        self.hovered.get()
    }

    /// 设置当前悬停单元。
    pub fn set_hovered(&self, cell: Option<(usize, usize)>) {
        self.hovered.set_if_changed(cell);
    }

    /// 当前选中单元 `(col, row)`（响应式）。
    pub fn selected(&self) -> Option<(usize, usize)> {
        self.selected.get()
    }

    /// 切换选中单元。
    pub fn toggle_selected(&self, cell: (usize, usize)) {
        let cur = self.selected.get_untracked();
        self.selected.set(if cur == Some(cell) { None } else { Some(cell) });
    }

    /// 色阶条悬停过滤的归一化中心位置（`0.0..=1.0`，用于突出相近数值区间）。
    pub fn highlight_ratio(&self) -> Option<f32> {
        self.highlight_ratio.get()
    }

    /// 设置色阶条悬停过滤位置。
    pub fn set_highlight_ratio(&self, ratio: Option<f32>) {
        self.highlight_ratio.set_if_changed(ratio.map(|r| r.clamp(0.0, 1.0)));
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前热力图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 仪表盘的无头状态（支持导出 SVG）。
#[derive(Clone, Copy)]
pub struct GaugeState {
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for GaugeState {
    fn default() -> Self {
        Self::new()
    }
}

impl GaugeState {
    /// 创建仪表盘无头状态。
    pub fn new() -> Self {
        Self { exporter: stored_value(None) }
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前仪表盘为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 漏斗图的无头交互状态（支持阶段显隐、悬停高亮、点击选中与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct FunnelState {
    hidden: Signal<BTreeSet<usize>>,
    hovered: Signal<Option<usize>>,
    selected: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for FunnelState {
    fn default() -> Self {
        Self::new()
    }
}

impl FunnelState {
    /// 创建漏斗图无头状态。
    pub fn new() -> Self {
        Self {
            hidden: signal(BTreeSet::new()),
            hovered: signal(None),
            selected: signal(None),
            exporter: stored_value(None),
        }
    }

    /// 查询第 `index` 个阶段是否可见（响应式）。
    pub fn is_stage_visible(&self, index: usize) -> bool {
        self.hidden.with(|s| !s.contains(&index))
    }

    /// 获取全部阶段可见性向量（响应式）。
    pub fn visibility_vec(&self, count: usize) -> Vec<bool> {
        self.hidden.with(|s| (0..count).map(|i| !s.contains(&i)).collect())
    }

    /// 切换阶段显隐。
    pub fn toggle_stage(&self, index: usize) {
        self.hidden.update(|s| {
            if !s.remove(&index) {
                s.insert(index);
            }
        });
    }

    /// 当前悬停阶段索引（响应式）。
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// 设置当前悬停阶段索引。
    pub fn set_hovered(&self, index: Option<usize>) {
        self.hovered.set_if_changed(index);
    }

    /// 当前选中阶段索引（响应式）。
    pub fn selected(&self) -> Option<usize> {
        self.selected.get()
    }

    /// 切换选中阶段。
    pub fn toggle_selected(&self, index: usize) {
        let cur = self.selected.get_untracked();
        self.selected.set(if cur == Some(index) { None } else { Some(index) });
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前漏斗图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 矩形树图的无头交互状态（支持下钻聚焦路径、面包屑回退、悬停高亮与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct TreemapState {
    drill_path: Signal<Vec<usize>>,
    hovered: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for TreemapState {
    fn default() -> Self {
        Self::new()
    }
}

impl TreemapState {
    /// 创建矩形树图无头状态（默认位于根节点）。
    pub fn new() -> Self {
        Self { drill_path: signal(Vec::new()), hovered: signal(None), exporter: stored_value(None) }
    }

    /// 读取当前下钻聚焦路径（每项为该层子节点索引，空切片表示根层级，响应式）。
    pub fn drill_path(&self) -> Vec<usize> {
        self.drill_path.get()
    }

    /// 下钻或跳转至指定索引路径。
    pub fn drill_to(&self, path: Vec<usize>) {
        self.hovered.set_if_changed(None);
        self.drill_path.set_if_changed(path);
    }

    /// 返回上一层级；若已在根层级则无操作。
    pub fn drill_up(&self) {
        self.hovered.set_if_changed(None);
        self.drill_path.update(|p| {
            p.pop();
        });
    }

    /// 一键复位至最顶层根视图。
    pub fn reset_drill(&self) {
        self.drill_to(Vec::new());
    }

    /// 当前悬停矩形块在布局中的序号（响应式）。
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// 设置当前悬停矩形块序号。
    pub fn set_hovered(&self, tile_index: Option<usize>) {
        self.hovered.set_if_changed(tile_index);
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前矩形树图（按当前下钻视口）为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 旭日图的无头交互状态（支持点击任意扇区下钻、点击中心圆盘返回上级、同路径高亮与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct SunburstState {
    drill_path: Signal<Vec<usize>>,
    hovered: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for SunburstState {
    fn default() -> Self {
        Self::new()
    }
}

impl SunburstState {
    /// 创建旭日图无头状态（默认位于根节点）。
    pub fn new() -> Self {
        Self { drill_path: signal(Vec::new()), hovered: signal(None), exporter: stored_value(None) }
    }

    /// 读取当前下钻聚焦路径（响应式）。
    pub fn drill_path(&self) -> Vec<usize> {
        self.drill_path.get()
    }

    /// 下钻或跳转至指定索引路径。
    pub fn drill_to(&self, path: Vec<usize>) {
        self.hovered.set_if_changed(None);
        self.drill_path.set_if_changed(path);
    }

    /// 返回上一层级。
    pub fn drill_up(&self) {
        self.hovered.set_if_changed(None);
        self.drill_path.update(|p| {
            p.pop();
        });
    }

    /// 一键复位至根层级。
    pub fn reset_drill(&self) {
        self.drill_to(Vec::new());
    }

    /// 当前悬停扇区在布局中的序号（响应式）。
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// 设置当前悬停扇区序号。
    pub fn set_hovered(&self, sector_index: Option<usize>) {
        self.hovered.set_if_changed(sector_index);
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前旭日图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 桑基图的无头交互状态（支持节点/链路悬停路径双向追溯高亮、选中固定与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct SankeyState {
    hovered_node: Signal<Option<usize>>,
    hovered_link: Signal<Option<usize>>,
    selected_node: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for SankeyState {
    fn default() -> Self {
        Self::new()
    }
}

impl SankeyState {
    /// 创建桑基图无头状态。
    pub fn new() -> Self {
        Self {
            hovered_node: signal(None),
            hovered_link: signal(None),
            selected_node: signal(None),
            exporter: stored_value(None),
        }
    }

    /// 当前悬停节点索引（响应式）。
    pub fn hovered_node(&self) -> Option<usize> {
        self.hovered_node.get()
    }

    /// 设置当前悬停节点索引（非空时清除链路悬停）。
    pub fn set_hovered_node(&self, node: Option<usize>) {
        if node.is_some() {
            self.hovered_link.set_if_changed(None);
        }
        self.hovered_node.set_if_changed(node);
    }

    /// 当前悬停链路索引（响应式）。
    pub fn hovered_link(&self) -> Option<usize> {
        self.hovered_link.get()
    }

    /// 设置当前悬停链路索引（非空时清除节点悬停）。
    pub fn set_hovered_link(&self, link: Option<usize>) {
        if link.is_some() {
            self.hovered_node.set_if_changed(None);
        }
        self.hovered_link.set_if_changed(link);
    }

    /// 清除全部悬停状态。
    pub fn clear_hover(&self) {
        self.hovered_node.set_if_changed(None);
        self.hovered_link.set_if_changed(None);
    }

    /// 当前选中锁定的节点索引（响应式）。
    pub fn selected_node(&self) -> Option<usize> {
        self.selected_node.get()
    }

    /// 显式设置或清空当前选中锁定节点。
    pub fn set_selected_node(&self, node: Option<usize>) {
        self.selected_node.set_if_changed(node);
    }

    /// 切换选中锁定节点。
    pub fn toggle_selected_node(&self, node: usize) {
        let cur = self.selected_node.get_untracked();
        self.selected_node.set(if cur == Some(node) { None } else { Some(node) });
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前桑基图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 瀑布图的无头交互状态（支持悬停、选中与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct WaterfallState {
    hovered: Signal<Option<usize>>,
    selected: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for WaterfallState {
    fn default() -> Self {
        Self::new()
    }
}

impl WaterfallState {
    /// 创建瀑布图无头状态。
    pub fn new() -> Self {
        Self { hovered: signal(None), selected: signal(None), exporter: stored_value(None) }
    }

    /// 当前悬停柱索引（响应式）。
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// 设置当前悬停柱索引。
    pub fn set_hovered(&self, index: Option<usize>) {
        self.hovered.set_if_changed(index);
    }

    /// 当前选中柱索引（响应式）。
    pub fn selected(&self) -> Option<usize> {
        self.selected.get()
    }

    /// 显式设置或清空当前选中柱索引。
    pub fn set_selected(&self, index: Option<usize>) {
        self.selected.set_if_changed(index);
    }

    /// 切换选中柱索引。
    pub fn toggle_selected(&self, index: usize) {
        let cur = self.selected.get_untracked();
        self.selected.set(if cur == Some(index) { None } else { Some(index) });
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前瀑布图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 南丁格尔玫瑰图的无头交互状态（支持花瓣显隐、悬停外移、点击选中与 SVG 导出）。
#[derive(Clone, Copy)]
pub struct RoseState {
    hidden: Signal<BTreeSet<usize>>,
    hovered: Signal<Option<usize>>,
    selected: Signal<Option<usize>>,
    exporter: StoredValue<Option<ExportFn>>,
}

impl Default for RoseState {
    fn default() -> Self {
        Self::new()
    }
}

impl RoseState {
    /// 创建南丁格尔玫瑰图无头状态。
    pub fn new() -> Self {
        Self {
            hidden: signal(BTreeSet::new()),
            hovered: signal(None),
            selected: signal(None),
            exporter: stored_value(None),
        }
    }

    /// 查询第 `index` 个花瓣是否可见（响应式）。
    pub fn is_slice_visible(&self, index: usize) -> bool {
        self.hidden.with(|s| !s.contains(&index))
    }

    /// 获取全部花瓣可见性向量（响应式）。
    pub fn visibility_vec(&self, count: usize) -> Vec<bool> {
        self.hidden.with(|s| (0..count).map(|i| !s.contains(&i)).collect())
    }

    /// 切换花瓣显隐（隐藏当前悬停或选中的花瓣时同步清理焦点，避免其余花瓣卡在压暗态）。
    pub fn toggle_slice(&self, index: usize) {
        let mut hidden_now = false;
        self.hidden.update(|s| {
            if !s.remove(&index) {
                s.insert(index);
                hidden_now = true;
            }
        });
        if hidden_now {
            if self.hovered.get_untracked() == Some(index) {
                self.hovered.set_if_changed(None);
            }
            if self.selected.get_untracked() == Some(index) {
                self.selected.set_if_changed(None);
            }
        }
    }

    /// 当前悬停花瓣索引（响应式）。
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// 设置当前悬停花瓣索引。
    pub fn set_hovered(&self, index: Option<usize>) {
        self.hovered.set_if_changed(index);
    }

    /// 当前选中花瓣索引（响应式）。
    pub fn selected(&self) -> Option<usize> {
        self.selected.get()
    }

    /// 显式设置或清空当前选中花瓣索引。
    pub fn set_selected(&self, index: Option<usize>) {
        self.selected.set_if_changed(index);
    }

    /// 切换选中花瓣索引。
    pub fn toggle_selected(&self, index: usize) {
        let cur = self.selected.get_untracked();
        self.selected.set(if cur == Some(index) { None } else { Some(index) });
    }

    pub(crate) fn set_exporter(&self, f: ExportFn) {
        self.exporter.set(Some(f));
    }

    /// 导出当前南丁格尔玫瑰图为矢量 SVG 文档字符串。
    pub fn export_svg(&self) -> Option<String> {
        let cb = self.exporter.get()?;
        Some(cb())
    }
}

/// 缩放允许的最小可见窗口占比（最多放大 50 倍）。
const MIN_ZOOM_SPAN: f64 = 0.02;

fn clamp_zoom(start: f64, end: f64) -> [f64; 2] {
    let mut lo = if start.is_finite() { start.clamp(0.0, 1.0 - MIN_ZOOM_SPAN) } else { 0.0 };
    let mut hi = if end.is_finite() { end.clamp(MIN_ZOOM_SPAN, 1.0) } else { 1.0 };
    if hi - lo < MIN_ZOOM_SPAN {
        if lo + MIN_ZOOM_SPAN <= 1.0 {
            hi = lo + MIN_ZOOM_SPAN;
        } else {
            lo = (1.0 - MIN_ZOOM_SPAN).max(0.0);
            hi = 1.0;
        }
    }
    [lo, hi]
}
