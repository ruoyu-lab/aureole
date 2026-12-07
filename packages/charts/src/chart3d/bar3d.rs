//! 3D 柱状矩阵图（[`Bar3DChart`] / [`bar_3d`] / [`bar_3d_matrix`]）：
//! 基于单次 GPU 实例化绘制倒角缎面柱体，支持 `X × Z` 二维类目网格、Oklab 连续色阶映射、
//! 柔和接触阴影、动态避让三面网格墙、逐柱 BVH 精确悬停 Tooltip 与单击选中回调。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    AxesLabels3D, AxesWalls3D, Axis3DOptions, BoxSize3D, Chart3DShellConfig, Chart3DState, ColorBarSpec, HoverHitFn,
    Tick3D, apply_chart3d_studio_environment, build_beveled_bar_mesh, build_chart3d_shell, category_ticks,
    resolve_numeric_axis, satin_chart_mat3d, to_linear,
};
use crate::color_scale::ColorScale;
use crate::legend::LegendPosition;
use crate::scale::LinearScale;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 柱状矩阵中的单根立柱数据条目。
#[derive(Clone, Debug, PartialEq)]
pub struct Bar3DItem {
    /// X 轴类目索引（0-based）。
    pub x: usize,
    /// Z 轴类目索引（0-based）。
    pub z: usize,
    /// Y 轴高度数值（支持正负值）。
    pub value: f64,
    /// 可选自定义标签（悬停提示优先展示）。
    pub label: Option<String>,
    /// 可选单柱自定义颜色（未指定时按色阶或主题色自动映射）。
    pub color: Option<Color>,
}

impl Bar3DItem {
    /// 构造一根位于 `(x, z)`、高度为 `value` 的 3D 柱体数据。
    pub fn new(x: usize, z: usize, value: f64) -> Self {
        Self { x, z, value, label: None, color: None }
    }

    /// 附加单柱显示标签。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 覆盖单柱颜色。
    pub const fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 求解后的单根 3D 立柱几何布局（第 3 层无头输出）。
#[derive(Clone, Debug)]
pub struct SolvedBar3D {
    /// 原输入数据下标。
    pub index: usize,
    /// X 轴类目索引。
    pub x: usize,
    /// Z 轴类目索引。
    pub z: usize,
    /// 原始数值。
    pub value: f64,
    /// 归一化色阶权重 `0.0..=1.0`。
    pub norm_value: f32,
    /// 世界空间底面中心坐标。
    pub base_pos: Vec3,
    /// 世界空间柱体尺寸 `(width, height, depth)`。
    pub size: Vec3,
    /// 解析后的显示颜色。
    pub color: Color,
    /// X 轴类目名。
    pub x_label: String,
    /// Z 轴类目名。
    pub z_label: String,
    /// 可选自定义标签。
    pub custom_label: Option<String>,
}

/// 3D 柱状矩阵图无头几何布局结果。
#[derive(Clone, Debug)]
pub struct Bar3DLayout {
    /// 全部有效立柱的求解几何。
    pub bars: Vec<SolvedBar3D>,
    /// Y 轴数值比例尺。
    pub y_scale: LinearScale,
    /// X 轴类目刻度。
    pub x_ticks: Vec<Tick3D>,
    /// Y 轴数值刻度。
    pub y_ticks: Vec<Tick3D>,
    /// Z 轴类目刻度。
    pub z_ticks: Vec<Tick3D>,
    /// 数据值域最小与最大值（供色阶图例展示）。
    pub value_range: (f64, f64),
}

/// 无头求解 3D 柱状矩阵图全部柱体坐标、高度与色彩映射（可独立用于单元测试或自定义场景）。
pub fn solve_bar3d(
    items: &[Bar3DItem],
    x_categories: &[String],
    z_categories: &[String],
    y_axis: &Axis3DOptions,
    box_size: BoxSize3D,
    bar_ratio: f32,
    color_scale: &ColorScale,
) -> Bar3DLayout {
    let max_x_idx = items.iter().map(|i| i.x).max().unwrap_or(0);
    let max_z_idx = items.iter().map(|i| i.z).max().unwrap_or(0);
    let nx = x_categories.len().max(max_x_idx + 1).max(1);
    let nz = z_categories.len().max(max_z_idx + 1).max(1);

    let x_cats: Vec<String> = (0..nx)
        .map(|i| x_categories.get(i).cloned().unwrap_or_else(|| format!("X{}", i + 1)))
        .collect();
    let z_cats: Vec<String> = (0..nz)
        .map(|i| z_categories.get(i).cloned().unwrap_or_else(|| format!("Z{}", i + 1)))
        .collect();

    let (mut v_min, mut v_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for it in items {
        if it.value.is_finite() {
            v_min = v_min.min(it.value);
            v_max = v_max.max(it.value);
        }
    }
    if !v_min.is_finite() || !v_max.is_finite() {
        v_min = 0.0;
        v_max = 1.0;
    }

    let (y_scale, y_ticks) = resolve_numeric_axis(v_min, v_max, y_axis, true);
    let zero_norm = y_scale.map(0.0).clamp(0.0, 1.0);
    let zero_y = zero_norm * box_size.height;

    let cell_w = box_size.width / (nx as f32);
    let cell_d = box_size.depth / (nz as f32);
    let ratio = bar_ratio.clamp(0.2, 0.92);
    let bw = cell_w * ratio;
    let bd = cell_d * ratio;

    let v_span = (v_max - v_min).max(1e-9);
    let mut bars = Vec::with_capacity(items.len());
    for (index, it) in items.iter().enumerate() {
        if !it.value.is_finite() {
            continue;
        }
        let cx = -box_size.width * 0.5 + (it.x as f32 + 0.5) * cell_w;
        let cz = -box_size.depth * 0.5 + (it.z as f32 + 0.5) * cell_d;
        let val_norm = y_scale.map(it.value).clamp(0.0, 1.0);
        let top_y = val_norm * box_size.height;
        let (base_y, height) = if top_y >= zero_y {
            (zero_y, (top_y - zero_y).max(0.015))
        } else {
            (top_y, (zero_y - top_y).max(0.015))
        };
        let t = ((it.value - v_min) / v_span).clamp(0.0, 1.0) as f32;
        let color = it.color.unwrap_or_else(|| color_scale.sample(t));

        bars.push(SolvedBar3D {
            index,
            x: it.x,
            z: it.z,
            value: it.value,
            norm_value: t,
            base_pos: Vec3::new(cx, base_y, cz),
            size: Vec3::new(bw, height, bd),
            color,
            x_label: x_cats[it.x.min(nx - 1)].clone(),
            z_label: z_cats[it.z.min(nz - 1)].clone(),
            custom_label: it.label.clone(),
        });
    }

    Bar3DLayout {
        bars,
        y_scale,
        x_ticks: category_ticks(&x_cats),
        y_ticks,
        z_ticks: category_ticks(&z_cats),
        value_range: (v_min, v_max),
    }
}

type Bar3DSelectFn = Rc<dyn Fn(usize, &Bar3DItem)>;

/// 3D 柱状矩阵图视图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Bar3DChart {
    items: Vec<Bar3DItem>,
    x_categories: Vec<String>,
    z_categories: Vec<String>,
    x_axis: Axis3DOptions,
    y_axis: Axis3DOptions,
    z_axis: Axis3DOptions,
    title: Option<String>,
    subtitle: Option<String>,
    color_scale: Option<ColorScale>,
    box_size: BoxSize3D,
    bar_ratio: f32,
    bevel: bool,
    show_toolbar: bool,
    show_colorbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    on_select: Option<Bar3DSelectFn>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 由 [`Bar3DItem`] 列表构造 3D 柱状矩阵图。
pub fn bar_3d(items: impl Into<Vec<Bar3DItem>>) -> Bar3DChart {
    Bar3DChart::new(items)
}

/// 由二维矩阵 `rows[z][x]` 与 X/Z 类目名快速构造 3D 柱状矩阵图。
pub fn bar_3d_matrix<X, Z, R>(
    x_categories: impl IntoIterator<Item = X>,
    z_categories: impl IntoIterator<Item = Z>,
    rows: impl IntoIterator<Item = R>,
) -> Bar3DChart
where
    X: Into<String>,
    Z: Into<String>,
    R: IntoIterator<Item = f64>,
{
    let x_cats: Vec<String> = x_categories.into_iter().map(Into::into).collect();
    let z_cats: Vec<String> = z_categories.into_iter().map(Into::into).collect();
    let mut items = Vec::new();
    for (zi, row) in rows.into_iter().enumerate() {
        for (xi, val) in row.into_iter().enumerate() {
            items.push(Bar3DItem::new(xi, zi, val));
        }
    }
    Bar3DChart::new(items).x_categories(x_cats).z_categories(z_cats)
}

impl Bar3DChart {
    /// 使用给定的 3D 柱体数据创建图表构建器。
    pub fn new(items: impl Into<Vec<Bar3DItem>>) -> Self {
        Self {
            items: items.into(),
            x_categories: Vec::new(),
            z_categories: Vec::new(),
            x_axis: Axis3DOptions::new(),
            y_axis: Axis3DOptions::new(),
            z_axis: Axis3DOptions::new(),
            title: None,
            subtitle: None,
            color_scale: None,
            box_size: BoxSize3D::default(),
            bar_ratio: 0.62,
            bevel: true,
            show_toolbar: true,
            show_colorbar: true,
            height: 400.0,
            state: None,
            tooltip_view: None,
            tooltip_style: Style::new(),
            root_style: None,
            on_select: None,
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

    /// 设置 X 轴类目标签列表。
    pub fn x_categories<S: Into<String>>(mut self, cats: impl IntoIterator<Item = S>) -> Self {
        self.x_categories = cats.into_iter().map(Into::into).collect();
        self
    }

    /// 设置 Z 轴类目标签列表。
    pub fn z_categories<S: Into<String>>(mut self, cats: impl IntoIterator<Item = S>) -> Self {
        self.z_categories = cats.into_iter().map(Into::into).collect();
        self
    }

    /// 配置 X 轴标题与网格。
    pub fn x_axis(mut self, axis: Axis3DOptions) -> Self {
        self.x_axis = axis;
        self
    }

    /// 配置 Y 轴（高度轴）标题、量程与刻度格式。
    pub fn y_axis(mut self, axis: Axis3DOptions) -> Self {
        self.y_axis = axis;
        self
    }

    /// 配置 Z 轴标题与网格。
    pub fn z_axis(mut self, axis: Axis3DOptions) -> Self {
        self.z_axis = axis;
        self
    }

    /// 设置按高度映射柱体颜色的 Oklab 连续色阶（默认跟随主题自动推导）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置三维数据盒体比例尺寸（宽、高、深，世界单位）。
    pub fn box_size(mut self, width: f32, height: f32, depth: f32) -> Self {
        self.box_size = BoxSize3D::new(width, height, depth);
        self
    }

    /// 设置单柱相对格子的占宽比（`0.2..=0.92`，默认 `0.62`）。
    pub fn bar_ratio(mut self, ratio: f32) -> Self {
        self.bar_ratio = ratio.clamp(0.2, 0.92);
        self
    }

    /// 开关柱体柔和倒角（默认 `true`，在棚拍光照下呈现出精致的立体棱线）。
    pub fn bevel(mut self, enabled: bool) -> Self {
        self.bevel = enabled;
        self
    }

    /// 控制是否显示右上角视角预设工具条（默认 `true`）。
    pub fn show_toolbar(mut self, show: bool) -> Self {
        self.show_toolbar = show;
        self
    }

    /// 控制是否显示右下角连续色阶标尺（默认 `true`）。
    pub fn show_colorbar(mut self, show: bool) -> Self {
        self.show_colorbar = show;
        self
    }

    /// 设置 3D 视口逻辑高度（默认 `400.0`）。
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(160.0);
        self
    }

    /// 绑定外部无头 [`Chart3DState`]（用于多视口联动或程序控制相机视角）。
    pub fn state(mut self, state: Chart3DState) -> Self {
        self.state = Some(state);
        self
    }

    /// 第 2 层内容插槽：自定义悬停 Tooltip 卡片内容。
    pub fn tooltip_view(mut self, render: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(render));
        self
    }

    /// 第 2 层样式：覆写悬停 Tooltip 容器样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = style.clone();
        self
    }

    /// 第 2 层样式：覆写根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = Some(style.clone());
        self
    }

    /// 注册单击柱体时的选中回调（传入数据索引与条目标题/数值）。
    pub fn on_select(mut self, handler: impl Fn(usize, &Bar3DItem) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }

    fn build(self) -> Element {
        let dark = palette().background.is_dark();
        let scale = self.color_scale.unwrap_or_else(ColorScale::from_theme);
        let layout = solve_bar3d(
            &self.items,
            &self.x_categories,
            &self.z_categories,
            &self.y_axis,
            self.box_size,
            self.bar_ratio,
            &scale,
        );

        let state = self.state.unwrap_or_else(|| Chart3DState::with_box(self.box_size));
        state.set_default_orbit(self.box_size.center(), 0.72, 0.44, self.box_size.default_distance());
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

        // 单次 GPU 实例化绘制全部 3D 倒角柱体
        let bar_mesh = scene.add_mesh(build_beveled_bar_mesh(if self.bevel { 0.08 } else { 0.0 }));
        let bar_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, false));
        let bar_node = scene.add_mesh_node("charts3d:bars", bar_mesh, bar_mat, Transform3D::IDENTITY);

        let instances: Vec<InstanceData> = layout
            .bars
            .iter()
            .map(|b| {
                InstanceData::new(Transform3D {
                    translation: b.base_pos,
                    rotation: Quat::IDENTITY,
                    scale: b.size,
                })
                .with_color(to_linear(b.color))
            })
            .collect();
        scene.set_instances(bar_node, instances);

        let bars_rc = Rc::new(layout.bars);
        let y_axis_fmt = self.y_axis.clone();
        let y_title = self.y_axis.title.clone().unwrap_or_else(|| "数值".to_owned());

        let bars_hover = Rc::clone(&bars_rc);
        let on_hover_hit: HoverHitFn =
            Rc::new(move |hit, anchor| {
                let h = hit?;
                if h.node != bar_node {
                    return None;
                }
                let inst_idx = h.instance?;
                let bar = bars_hover.get(inst_idx)?;
                let title = bar
                    .custom_label
                    .clone()
                    .unwrap_or_else(|| format!("{} · {}", bar.x_label, bar.z_label));
                Some(ChartHover {
                    title,
                    x_value: bar.x as f64,
                    anchor,
                    items: vec![ChartHoverItem {
                        series_index: 0,
                        name: y_title.clone(),
                        color: bar.color,
                        value: bar.value,
                        formatted_value: y_axis_fmt.format_value(bar.value),
                        point: anchor,
                        point_label: None,
                    }],
                })
            });

        let items_rc = Rc::new(self.items);
        let bars_click = Rc::clone(&bars_rc);
        let on_select = self.on_select;
        let on_click_hit: Option<Rc<dyn Fn(Option<PickHit>)>> = Some(Rc::new(move |hit| {
            if let Some(h) = hit
                && h.node == bar_node
                && let Some(inst_idx) = h.instance
                && let Some(bar) = bars_click.get(inst_idx)
            {
                state.selected.set(Some(bar.index));
                if let Some(ref cb) = on_select
                    && let Some(raw) = items_rc.get(bar.index)
                {
                    cb(bar.index, raw);
                }
            } else {
                state.selected.set(None);
            }
        }));

        let colorbar = self.show_colorbar.then(|| ColorBarSpec {
            scale,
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
            legend_entries: Vec::new(),
            legend_position: LegendPosition::None,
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
            on_click_hit,
            on_drag_state: None,
            on_frame: None,
            extra_sync: None,
        });
        for f in self.after {
            el = f(el);
        }
        el
    }
}

impl View for Bar3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Bar3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
