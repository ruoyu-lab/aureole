//! 3D 频谱瀑布 / 层叠山脊带状图（[`Ribbon3DChart`] / [`ribbon_3d`]）：
//! 将多组一维序列（如音频 FFT 频谱、多时段延迟分布、多通道遥测波形）沿 Z 深度轴排布为实体拉伸山脊带，
//! 支持平滑样条插值、按高度 Oklab 色阶渐变着色、柔和接触阴影、图例交互显隐与逐片 BVH 精确悬停读数。

use std::collections::HashMap;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole::Appearance;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    AxesLabels3D, AxesWalls3D, Axis3DOptions, BoxSize3D, Chart3DShellConfig, Chart3DState, ColorBarSpec, HoverHitFn,
    SceneSyncFn, Tick3D, apply_chart3d_studio_environment, build_chart3d_shell, category_ticks, resolve_numeric_axis,
    satin_chart_mat3d, to_linear,
};
use crate::color_scale::ColorScale;
use crate::legend::{LegendEntry, LegendPosition};
use crate::parts::ChartPalette;
use crate::scale::LinearScale;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 频谱瀑布图中的单条深度切片序列。
#[derive(Clone, Debug, PartialEq)]
pub struct Ribbon3DSeries {
    /// 切片名称（展示在 Z 轴刻度、图例与悬停浮卡中）。
    pub name: String,
    /// 沿 X 轴排列的高度采样值列表。
    pub values: Vec<f64>,
    /// 可选单条切片主题色（未启用色阶时生效）。
    pub color: Option<Color>,
}

impl Ribbon3DSeries {
    /// 按名称与高度采样列表构造一条 3D 瀑布带切片。
    pub fn new(name: impl Into<String>, values: impl Into<Vec<f64>>) -> Self {
        Self { name: name.into(), values: values.into(), color: None }
    }

    /// 设置该切片的自定义颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 求解后的单条 3D 频谱瀑布带网格与元数据。
#[derive(Clone, Debug)]
pub struct SolvedRibbon3DSeries {
    /// 切片名称。
    pub name: String,
    /// 图例基础色。
    pub base_color: Color,
    /// 闭合实体拉伸山脊带三维网格。
    pub mesh: MeshData,
    /// 沿 X 的原始有效数值列表（用于悬停反推读数）。
    pub values: Vec<f64>,
    /// Z 轴世界中心坐标。
    pub z_world: f32,
}

/// [`solve_ribbon3d`] 的完整无头求解结果。
#[derive(Clone, Debug)]
pub struct Ribbon3DLayout {
    /// 全部求解后的 3D 瀑布带切片。
    pub series: Vec<SolvedRibbon3DSeries>,
    /// X 轴类目名称（若未指定则自动生成数值刻度）。
    pub x_labels: Vec<String>,
    /// X 轴刻度。
    pub x_ticks: Vec<Tick3D>,
    /// Y 轴比例尺。
    pub y_scale: LinearScale,
    /// Y 轴刻度。
    pub y_ticks: Vec<Tick3D>,
    /// Z 轴刻度（对应各切片名称）。
    pub z_ticks: Vec<Tick3D>,
    /// 高度数值范围 `(min, max)`。
    pub value_range: (f64, f64),
}

/// 无头求解 3D 频谱瀑布图所有闭合拉伸山脊网格与三轴刻度。
pub fn solve_ribbon3d(
    series: &[Ribbon3DSeries],
    x_categories: &[String],
    x_axis: &Axis3DOptions,
    y_axis: &Axis3DOptions,
    box_size: BoxSize3D,
    thickness_ratio: f32,
    smooth: bool,
    palette_colors: &ChartPalette,
    color_scale: Option<&ColorScale>,
) -> Ribbon3DLayout {
    let mut max_len = 0usize;
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for s in series {
        max_len = max_len.max(s.values.len());
        for &v in &s.values {
            if v.is_finite() {
                y_min = y_min.min(v);
                y_max = y_max.max(v);
            }
        }
    }
    if !y_min.is_finite() {
        y_min = 0.0;
        y_max = 1.0;
    }

    let (y_scale, y_ticks) = resolve_numeric_axis(y_min, y_max, y_axis, true);
    let val_span = (y_max - y_min).max(1e-9);

    let x_labels: Vec<String> = if !x_categories.is_empty() {
        x_categories.to_vec()
    } else {
        (0..max_len).map(|i| x_axis.format_value(i as f64)).collect()
    };

    let x_ticks: Vec<Tick3D> = if !x_categories.is_empty() {
        let count = x_categories.len();
        let max_ticks = x_axis.tick_count.unwrap_or(6).max(2);
        let step = (count / max_ticks).max(1);
        x_categories
            .iter()
            .enumerate()
            .filter(|&(i, _)| i % step == 0 || i + 1 == count)
            .map(|(i, lbl)| Tick3D {
                norm: if count <= 1 { 0.5 } else { i as f32 / (count - 1) as f32 },
                label: lbl.clone(),
            })
            .collect()
    } else {
        let (_, ticks) = resolve_numeric_axis(0.0, (max_len.saturating_sub(1)) as f64, x_axis, true);
        ticks
    };

    let z_names: Vec<String> = series.iter().map(|s| s.name.clone()).collect();
    let z_ticks = category_ticks(&z_names);

    let n_ser = series.len().max(1);
    let slot_d = box_size.depth / (n_ser as f32);
    let half_t = (slot_d * thickness_ratio.clamp(0.10, 0.72) * 0.5).clamp(0.025, 0.24);

    let mut solved = Vec::with_capacity(series.len());
    for (si, ser) in series.iter().enumerate() {
        let base_color = ser.color.unwrap_or_else(|| palette_colors.color_at(si));
        let z_norm = (si as f32 + 0.5) / (n_ser as f32);
        let z_world = (z_norm - 0.5) * box_size.depth;

        let raw_n = ser.values.len();
        let mut pts_xy: Vec<(f32, f32, f32)> = Vec::with_capacity(raw_n);
        for (ix, &v) in ser.values.iter().enumerate() {
            let val = if v.is_finite() { v } else { y_min };
            let nx = if raw_n <= 1 { 0.5 } else { ix as f32 / (raw_n - 1) as f32 };
            let ny = y_scale.map(val).clamp(0.0, 1.0);
            let t_col = ((val - y_min) / val_span).clamp(0.0, 1.0) as f32;
            pts_xy.push(((nx - 0.5) * box_size.width, (ny * box_size.height).max(0.015), t_col));
        }

        let dense_xy = if smooth && pts_xy.len() >= 3 {
            let sub = if pts_xy.len() > 64 { 2 } else { 4 };
            subdivide_ribbon_xy(&pts_xy, sub)
        } else {
            pts_xy
        };

        let mesh = build_ribbon_solid_mesh(&dense_xy, z_world, half_t, base_color, color_scale);
        solved.push(SolvedRibbon3DSeries {
            name: ser.name.clone(),
            base_color,
            mesh,
            values: ser.values.clone(),
            z_world,
        });
    }

    Ribbon3DLayout { series: solved, x_labels, x_ticks, y_scale, y_ticks, z_ticks, value_range: (y_min, y_max) }
}

/// 3D 频谱瀑布 / 层叠山脊带状图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Ribbon3DChart {
    series: Vec<Ribbon3DSeries>,
    x_categories: Vec<String>,
    x_axis: Axis3DOptions,
    y_axis: Axis3DOptions,
    z_axis: Axis3DOptions,
    title: Option<String>,
    subtitle: Option<String>,
    color_scale: Option<ColorScale>,
    box_size: BoxSize3D,
    thickness_ratio: f32,
    smooth: bool,
    legend_position: LegendPosition,
    show_toolbar: bool,
    show_colorbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 由多条 [`Ribbon3DSeries`] 构造 3D 频谱瀑布 / 层叠带状图。
pub fn ribbon_3d(series: impl Into<Vec<Ribbon3DSeries>>) -> Ribbon3DChart {
    Ribbon3DChart::new(series)
}

impl Ribbon3DChart {
    /// 创建 3D 频谱瀑布图构建器。
    pub fn new(series: impl Into<Vec<Ribbon3DSeries>>) -> Self {
        Self {
            series: series.into(),
            x_categories: Vec::new(),
            x_axis: Axis3DOptions::new(),
            y_axis: Axis3DOptions::new(),
            z_axis: Axis3DOptions::new(),
            title: None,
            subtitle: None,
            color_scale: None,
            box_size: BoxSize3D::new(4.6, 2.5, 4.4),
            thickness_ratio: 0.30,
            smooth: true,
            legend_position: LegendPosition::Top,
            show_toolbar: true,
            show_colorbar: true,
            height: 420.0,
            state: None,
            tooltip_view: None,
            tooltip_style: Style::new(),
            root_style: None,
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

    /// 设置 X 轴类目名称（如频率档位或时段）。
    pub fn x_categories<S: Into<String>>(mut self, cats: impl IntoIterator<Item = S>) -> Self {
        self.x_categories = cats.into_iter().map(Into::into).collect();
        self
    }

    /// 配置 X 轴。
    pub fn x_axis(mut self, axis: Axis3DOptions) -> Self {
        self.x_axis = axis;
        self
    }

    /// 配置 Y 轴（高度数值轴）。
    pub fn y_axis(mut self, axis: Axis3DOptions) -> Self {
        self.y_axis = axis;
        self
    }

    /// 配置 Z 轴（深度切片轴）。
    pub fn z_axis(mut self, axis: Axis3DOptions) -> Self {
        self.z_axis = axis;
        self
    }

    /// 启用沿山脊高度的连续 Oklab 色阶渐变着色。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置三维数据盒体尺寸。
    pub fn box_size(mut self, width: f32, height: f32, depth: f32) -> Self {
        self.box_size = BoxSize3D::new(width, height, depth);
        self
    }

    /// 设置单条山脊带占深度格宽的比例（`0.10..=0.72`，默认 `0.30`）。
    pub fn thickness_ratio(mut self, ratio: f32) -> Self {
        self.thickness_ratio = ratio.clamp(0.10, 0.72);
        self
    }

    /// 开关 X 方向样条平滑插值（默认 `true`）。
    pub fn smooth(mut self, smooth: bool) -> Self {
        self.smooth = smooth;
        self
    }

    /// 设置图例位置（默认置顶）。
    pub fn legend(mut self, pos: LegendPosition) -> Self {
        self.legend_position = pos;
        self
    }

    /// 控制是否显示右上角视角预设工具条。
    pub fn show_toolbar(mut self, show: bool) -> Self {
        self.show_toolbar = show;
        self
    }

    /// 控制是否显示右下角连续色阶标尺（仅在启用 `.color_scale(..)` 时显示）。
    pub fn show_colorbar(mut self, show: bool) -> Self {
        self.show_colorbar = show;
        self
    }

    /// 设置 3D 视口逻辑高度（默认 `420.0`）。
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(200.0);
        self
    }

    /// 绑定外部无头 [`Chart3DState`] 状态句柄。
    pub fn state(mut self, state: Chart3DState) -> Self {
        self.state = Some(state);
        self
    }

    /// 自定义悬停提示浮卡内容插槽。
    pub fn tooltip_view(mut self, f: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(f));
        self
    }

    /// 局部覆盖提示浮卡容器样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = style.clone();
        self
    }

    /// 局部覆盖外层根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = Some(style.clone());
        self
    }

    /// 构建 3D 频谱瀑布图元素。
    pub fn build(self) -> Element {
        let dark = palette().background.is_dark() || aureole::appearance() == Appearance::Dark;
        let chart_pal = ChartPalette::from_theme();
        let layout = solve_ribbon3d(
            &self.series,
            &self.x_categories,
            &self.x_axis,
            &self.y_axis,
            self.box_size,
            self.thickness_ratio,
            self.smooth,
            &chart_pal,
            self.color_scale.as_ref(),
        );

        let state = self.state.unwrap_or_else(|| Chart3DState::with_box(self.box_size));
        state.set_default_orbit(self.box_size.center(), 0.68, 0.46, self.box_size.default_distance());
        let scene = state.scene();
        apply_chart3d_studio_environment(&scene, dark);

        let x_norms: Vec<f32> = layout.x_ticks.iter().map(|t| t.norm).collect();
        let y_norms: Vec<f32> = layout.y_ticks.iter().map(|t| t.norm).collect();
        let z_norms: Vec<f32> = layout.z_ticks.iter().map(|t| t.norm).collect();
        let walls = AxesWalls3D::build(
            &scene,
            self.box_size,
            &x_norms,
            &y_norms,
            &z_norms,
            self.x_axis.show_grid,
            self.y_axis.show_grid,
            self.z_axis.show_grid,
            dark,
        );

        let ribbon_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, false));
        let mut node_to_series: HashMap<NodeId, usize> = HashMap::new();
        let mut series_nodes: Vec<NodeId> = Vec::with_capacity(layout.series.len());
        let mut legend_entries: Vec<LegendEntry> = Vec::with_capacity(layout.series.len());
        let mut hover_data: Vec<(String, Color, Vec<f64>)> = Vec::with_capacity(layout.series.len());

        for (si, ser) in layout.series.into_iter().enumerate() {
            legend_entries.push(LegendEntry { index: si, name: ser.name.clone(), color: ser.base_color, visible: true });
            let mesh_id = scene.add_mesh(ser.mesh);
            let node = scene.add_mesh_node(
                format!("charts3d:ribbon-series-{si}"),
                mesh_id,
                ribbon_mat,
                Transform3D::IDENTITY,
            );
            node_to_series.insert(node, si);
            series_nodes.push(node);
            hover_data.push((ser.name, ser.base_color, ser.values));
        }

        let hover_rc = Rc::new(hover_data);
        let node_map_rc = Rc::new(node_to_series);
        let x_labels_rc = Rc::new(layout.x_labels);
        let box_w = self.box_size.width;
        let y_fmt = self.y_axis.clone();
        let y_title = self.y_axis.title.clone().unwrap_or_else(|| "幅值".to_owned());
        let cs_hover = self.color_scale.clone();
        let val_range = layout.value_range;

        let on_hover_hit: HoverHitFn = Rc::new(move |hit, anchor| {
            let h = hit?;
            let &si = node_map_rc.get(&h.node)?;
            let (ref name, base_col, ref values) = hover_rc[si];
            if values.is_empty() {
                return None;
            }
            let nx = (h.point.x / box_w + 0.5).clamp(0.0, 1.0);
            let ix = ((nx * (values.len().saturating_sub(1)) as f32).round() as usize).min(values.len() - 1);
            let v = values[ix];
            let x_lbl = x_labels_rc.get(ix).cloned().unwrap_or_else(|| format!("#{ix}"));
            let col = if let Some(ref cs) = cs_hover {
                let t = ((v - val_range.0) / (val_range.1 - val_range.0).max(1e-9)).clamp(0.0, 1.0) as f32;
                cs.sample(t)
            } else {
                base_col
            };
            Some(ChartHover {
                title: format!("{name} · {x_lbl}"),
                x_value: ix as f64,
                anchor,
                items: vec![ChartHoverItem {
                    series_index: si,
                    name: y_title.clone(),
                    color: col,
                    value: v,
                    formatted_value: y_fmt.format_value(v),
                    point: anchor,
                    point_label: None,
                }],
            })
        });

        let extra_sync: Option<SceneSyncFn> = Some(Rc::new(move |sc, _dark| {
            let hidden = state.hidden_series.get();
            for (si, &node) in series_nodes.iter().enumerate() {
                let vis = !hidden.get(si).copied().unwrap_or(false);
                sc.set_visible(node, vis);
            }
        }));

        let colorbar = self.show_colorbar.then_some(()).and(self.color_scale).map(|cs| ColorBarSpec {
            scale: cs,
            min_label: self.y_axis.format_value(layout.value_range.0),
            max_label: self.y_axis.format_value(layout.value_range.1),
            title: self.y_axis.title.clone(),
        });

        let mut el = build_chart3d_shell(Chart3DShellConfig {
            state,
            box_size: self.box_size,
            walls: Some(walls),
            labels: Some(AxesLabels3D {
                x_ticks: layout.x_ticks,
                y_ticks: layout.y_ticks,
                z_ticks: layout.z_ticks,
                x_title: self.x_axis.title,
                y_title: self.y_axis.title,
                z_title: self.z_axis.title,
            }),
            extra_anchors: Vec::new(),
            title: self.title,
            subtitle: self.subtitle,
            legend_entries,
            legend_position: self.legend_position,
            colorbar,
            show_toolbar: self.show_toolbar,
            continuous: false,
            surface_handle: None,
            auto_studio_env: true,
            stage_bg: None,
            tooltip_view: self.tooltip_view,
            tooltip_style: self.tooltip_style,
            root_style: self.root_style,
            height: self.height,
            on_hover_hit,
            on_click_hit: None,
            on_drag_state: None,
            on_frame: None,
            extra_sync,
        });
        for f in self.after {
            el = f(el);
        }
        el
    }
}

impl View for Ribbon3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Ribbon3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

/// 对 `(x, y, color_t)` 一维采样点做单调保形 Catmull-Rom 细分（限制高度不低于底面）。
fn subdivide_ribbon_xy(pts: &[(f32, f32, f32)], sub: usize) -> Vec<(f32, f32, f32)> {
    let n = pts.len();
    if n < 3 || sub <= 1 {
        return pts.to_vec();
    }
    let mut out = Vec::with_capacity((n - 1) * sub + 1);
    for i in 0..(n - 1) {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(n - 1)];
        let y_lo = p1.1.min(p2.1) * 0.96;
        let y_hi = p1.1.max(p2.1) * 1.04;
        let steps = if i + 2 == n { sub + 1 } else { sub };
        for s in 0..steps {
            let t = s as f32 / sub as f32;
            let t2 = t * t;
            let t3 = t2 * t;
            let x = p1.0 + (p2.0 - p1.0) * t;
            let y_raw = (p1.1 * 2.0
                + (p2.1 - p0.1) * t
                + (p0.1 * 2.0 - p1.1 * 5.0 + p2.1 * 4.0 - p3.1) * t2
                + (-p0.1 + p1.1 * 3.0 - p2.1 * 3.0 + p3.1) * t3)
                * 0.5;
            let y = y_raw.clamp(y_lo.max(0.012), y_hi.max(0.012));
            let c_t = (p1.2 + (p2.2 - p1.2) * t).clamp(0.0, 1.0);
            out.push((x, y, c_t));
        }
    }
    out
}

/// 构造闭合三维实体拉伸山脊带网格（前壁 + 后壁 + 光滑斜顶脊 + 底封 + 左右端封）。
fn build_ribbon_solid_mesh(
    pts: &[(f32, f32, f32)],
    z_center: f32,
    half_t: f32,
    base_color: Color,
    color_scale: Option<&ColorScale>,
) -> MeshData {
    let n = pts.len();
    if n < 2 {
        return MeshData::new(Vec::new(), Vec::new());
    }
    let zf = z_center + half_t;
    let zb = z_center - half_t;
    let base_lin = to_linear(base_color);
    let color_at = |t_col: f32, y_frac: f32| -> [f32; 4] {
        if let Some(cs) = color_scale {
            let c = to_linear(cs.sample((t_col * y_frac).clamp(0.0, 1.0)));
            let shade = 0.72 + 0.28 * y_frac;
            [c[0] * shade, c[1] * shade, c[2] * shade, 1.0]
        } else {
            let shade = 0.62 + 0.42 * y_frac;
            [(base_lin[0] * shade).min(1.0), (base_lin[1] * shade).min(1.0), (base_lin[2] * shade).min(1.0), 1.0]
        }
    };

    let mut vertices = Vec::with_capacity(n * 10 + 16);
    let mut indices = Vec::with_capacity((n - 1) * 24 + 24);

    // 1. 前立壁（+Z）
    let front_base = vertices.len() as u32;
    for (i, &(x, y, ct)) in pts.iter().enumerate() {
        let u = i as f32 / (n - 1) as f32;
        vertices.push(Vertex3D::new([x, 0.0, zf], [0.0, 0.0, 1.0], [u, 0.0]).with_color(color_at(ct, 0.15)));
        vertices.push(Vertex3D::new([x, y, zf], [0.0, 0.0, 1.0], [u, 1.0]).with_color(color_at(ct, 1.0)));
    }
    for i in 0..(n as u32 - 1) {
        let a = front_base + i * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        // (c - a) = +X, (b - a) = +Y => +X × +Y = +Z
        indices.extend_from_slice(&[a, c, d, a, d, b]);
    }

    // 2. 后立壁（-Z）
    let back_base = vertices.len() as u32;
    for (i, &(x, y, ct)) in pts.iter().enumerate() {
        let u = i as f32 / (n - 1) as f32;
        vertices.push(Vertex3D::new([x, 0.0, zb], [0.0, 0.0, -1.0], [u, 0.0]).with_color(color_at(ct, 0.15)));
        vertices.push(Vertex3D::new([x, y, zb], [0.0, 0.0, -1.0], [u, 1.0]).with_color(color_at(ct, 1.0)));
    }
    for i in 0..(n as u32 - 1) {
        let a = back_base + i * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        indices.extend_from_slice(&[a, d, c, a, b, d]);
    }

    // 3. 光滑顶脊面（法线沿坡度平滑插值，高光自然流过每个波峰）
    let top_base = vertices.len() as u32;
    for i in 0..n {
        let (x, y, ct) = pts[i];
        let u = i as f32 / (n - 1) as f32;
        let i_prev = i.saturating_sub(1);
        let i_next = (i + 1).min(n - 1);
        let dx = (pts[i_next].0 - pts[i_prev].0).max(1e-4);
        let dy = pts[i_next].1 - pts[i_prev].1;
        let slope_n = Vec3::new(-dy, dx, 0.0).normalize_or_zero().to_array();
        let top_col = color_at(ct, 1.0);
        // 顶脊微提亮以清晰勾勒轮廓
        let crest = [(top_col[0] * 1.08).min(1.0), (top_col[1] * 1.08).min(1.0), (top_col[2] * 1.08).min(1.0), 1.0];
        vertices.push(Vertex3D::new([x, y, zb], slope_n, [u, 0.0]).with_color(crest));
        vertices.push(Vertex3D::new([x, y, zf], slope_n, [u, 1.0]).with_color(crest));
    }
    for i in 0..(n as u32 - 1) {
        let a = top_base + i * 2; // (x0, zb)
        let b = a + 1; // (x0, zf)
        let c = a + 2; // (x1, zb)
        let d = a + 3; // (x1, zf)
        // (b - a) = +Z, (c - a) = +X => +Z × +X = +Y
        indices.extend_from_slice(&[a, b, d, a, d, c]);
    }

    // 4. 底面封口（-Y）
    let bot_base = vertices.len() as u32;
    for (i, &(x, _, ct)) in pts.iter().enumerate() {
        let u = i as f32 / (n - 1) as f32;
        let c = color_at(ct, 0.15);
        vertices.push(Vertex3D::new([x, 0.0, zb], [0.0, -1.0, 0.0], [u, 0.0]).with_color(c));
        vertices.push(Vertex3D::new([x, 0.0, zf], [0.0, -1.0, 0.0], [u, 1.0]).with_color(c));
    }
    for i in 0..(n as u32 - 1) {
        let a = bot_base + i * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        indices.extend_from_slice(&[a, d, b, a, c, d]);
    }

    // 5. 左右端封口（-X 与 +X）
    let (x0, y0, ct0) = pts[0];
    let left_c0 = color_at(ct0, 0.15);
    let left_c1 = color_at(ct0, 1.0);
    let lb = vertices.len() as u32;
    vertices.push(Vertex3D::new([x0, 0.0, zb], [-1.0, 0.0, 0.0], [0.0, 0.0]).with_color(left_c0));
    vertices.push(Vertex3D::new([x0, 0.0, zf], [-1.0, 0.0, 0.0], [1.0, 0.0]).with_color(left_c0));
    vertices.push(Vertex3D::new([x0, y0, zf], [-1.0, 0.0, 0.0], [1.0, 1.0]).with_color(left_c1));
    vertices.push(Vertex3D::new([x0, y0, zb], [-1.0, 0.0, 0.0], [0.0, 1.0]).with_color(left_c1));
    indices.extend_from_slice(&[lb, lb + 1, lb + 2, lb, lb + 2, lb + 3]);

    let (x1, y1, ct1) = pts[n - 1];
    let right_c0 = color_at(ct1, 0.15);
    let right_c1 = color_at(ct1, 1.0);
    let rb = vertices.len() as u32;
    vertices.push(Vertex3D::new([x1, 0.0, zf], [1.0, 0.0, 0.0], [0.0, 0.0]).with_color(right_c0));
    vertices.push(Vertex3D::new([x1, 0.0, zb], [1.0, 0.0, 0.0], [1.0, 0.0]).with_color(right_c0));
    vertices.push(Vertex3D::new([x1, y1, zb], [1.0, 0.0, 0.0], [1.0, 1.0]).with_color(right_c1));
    vertices.push(Vertex3D::new([x1, y1, zf], [1.0, 0.0, 0.0], [0.0, 1.0]).with_color(right_c1));
    indices.extend_from_slice(&[rb, rb + 1, rb + 2, rb, rb + 2, rb + 3]);

    MeshData::new(vertices, indices)
}
