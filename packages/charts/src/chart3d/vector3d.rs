//! 3D 向量场 / 流场箭头图（[`VectorField3DChart`] / [`vector_field_3d`]）：
//! 基于单次 GPU 实例化流线型三维锥箭网格，同时编码空间位置 `(X, Y, Z)`、矢量方向 `(vx, vy, vz)`、
//! 模长尺寸与 Oklab 色阶颜色，支持数学函数采样与逐箭 BVH 精确悬停读数（适合流体、风场、电磁偶极子与梯度场可视化）。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole::Appearance;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    AxesLabels3D, AxesWalls3D, Axis3DOptions, BoxSize3D, Chart3DShellConfig, Chart3DState, ClickHitFn, ColorBarSpec,
    HoverHitFn, Tick3D, apply_chart3d_studio_environment, build_arrow_mesh, build_chart3d_shell, quat_from_y_to,
    resolve_numeric_axis, satin_chart_mat3d, to_linear,
};
use crate::color_scale::ColorScale;
use crate::legend::LegendPosition;
use crate::scale::{LinearScale, format_compact_number};
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 向量场中的单个空间矢量采样点。
#[derive(Clone, Debug, PartialEq)]
pub struct Vector3DSample {
    /// 空间位置 X。
    pub x: f64,
    /// 空间位置 Y。
    pub y: f64,
    /// 空间位置 Z。
    pub z: f64,
    /// 向量分量 `vx`。
    pub vx: f64,
    /// 向量分量 `vy`。
    pub vy: f64,
    /// 向量分量 `vz`。
    pub vz: f64,
    /// 可选自定义名称。
    pub label: Option<String>,
}

impl Vector3DSample {
    /// 按位置 `(x, y, z)` 与矢量 `(vx, vy, vz)` 构造单个采样点。
    pub fn new(x: f64, y: f64, z: f64, vx: f64, vy: f64, vz: f64) -> Self {
        Self { x, y, z, vx, vy, vz, label: None }
    }

    /// 设置自定义节点名称。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 计算三维矢量欧氏模长 `|v|`。
    #[inline]
    pub fn magnitude(&self) -> f64 {
        (self.vx * self.vx + self.vy * self.vy + self.vz * self.vz).sqrt()
    }
}

/// 无头求解后的单支 3D 矢量箭头几何。
#[derive(Clone, Debug)]
pub struct SolvedVector3D {
    /// 原始数据索引。
    pub index: usize,
    /// 原始空间坐标 `(x, y, z)`。
    pub coords: (f64, f64, f64),
    /// 原始向量分量 `(vx, vy, vz)`。
    pub vector: (f64, f64, f64),
    /// 矢量模长 `|v|`。
    pub magnitude: f64,
    /// 箭尾世界坐标（居中锚定在采样点附近）。
    pub origin: Vec3,
    /// 归一化方向向量。
    pub direction: Vec3,
    /// 箭头世界长度。
    pub length: f32,
    /// 箭杆粗细比例。
    pub thickness: f32,
    /// Oklab 色阶映射颜色。
    pub color: Color,
    /// 可选标签。
    pub label: Option<String>,
}

/// [`solve_vector_field3d`] 的完整无头求解结果。
#[derive(Clone, Debug)]
pub struct VectorField3DLayout {
    /// 全部求解后的三维矢量箭头。
    pub arrows: Vec<SolvedVector3D>,
    /// X 轴数值比例尺。
    pub x_scale: LinearScale,
    /// Y 轴数值比例尺。
    pub y_scale: LinearScale,
    /// Z 轴数值比例尺。
    pub z_scale: LinearScale,
    /// X 轴刻度。
    pub x_ticks: Vec<Tick3D>,
    /// Y 轴刻度。
    pub y_ticks: Vec<Tick3D>,
    /// Z 轴刻度。
    pub z_ticks: Vec<Tick3D>,
    /// 模长范围 `(min, max)`。
    pub magnitude_range: (f64, f64),
}

/// 无头求解 3D 向量场全部箭头姿态、尺寸、颜色与三轴比例尺。
pub fn solve_vector_field3d(
    samples: &[Vector3DSample],
    x_axis: &Axis3DOptions,
    y_axis: &Axis3DOptions,
    z_axis: &Axis3DOptions,
    box_size: BoxSize3D,
    length_range: (f32, f32),
    color_scale: &ColorScale,
) -> VectorField3DLayout {
    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut z_min, mut z_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut m_min, mut m_max) = (f64::INFINITY, f64::NEG_INFINITY);

    for s in samples {
        if s.x.is_finite() && s.y.is_finite() && s.z.is_finite() {
            x_min = x_min.min(s.x);
            x_max = x_max.max(s.x);
            y_min = y_min.min(s.y);
            y_max = y_max.max(s.y);
            z_min = z_min.min(s.z);
            z_max = z_max.max(s.z);
            let m = s.magnitude();
            if m.is_finite() && m > 1e-9 {
                m_min = m_min.min(m);
                m_max = m_max.max(m);
            }
        }
    }

    let pad_bounds = |lo: f64, hi: f64| -> (f64, f64) {
        if !lo.is_finite() || !hi.is_finite() {
            return (0.0, 1.0);
        }
        let span = (hi - lo).abs();
        let pad = if span > 1e-9 { span * 0.12 } else { 1.0 };
        (lo - pad, hi + pad)
    };
    let (xp0, xp1) = pad_bounds(x_min, x_max);
    let (yp0, yp1) = pad_bounds(y_min, y_max);
    let (zp0, zp1) = pad_bounds(z_min, z_max);

    let (x_scale, x_ticks) = resolve_numeric_axis(xp0, xp1, x_axis, false);
    let (y_scale, y_ticks) = resolve_numeric_axis(yp0, yp1, y_axis, false);
    let (z_scale, z_ticks) = resolve_numeric_axis(zp0, zp1, z_axis, false);

    if !m_min.is_finite() {
        m_min = 0.0;
        m_max = 1.0;
    }
    let m_span = (m_max - m_min).max(1e-9);
    let len_lo = length_range.0.clamp(0.08, 1.2);
    let len_hi = length_range.1.max(len_lo + 0.04).min(1.6);

    let mut arrows = Vec::with_capacity(samples.len());
    for (i, s) in samples.iter().enumerate() {
        if !s.x.is_finite() || !s.y.is_finite() || !s.z.is_finite() {
            continue;
        }
        let mag = s.magnitude();
        if !mag.is_finite() || mag <= 1e-9 {
            continue;
        }
        let dir = Vec3::new((s.vx / mag) as f32, (s.vy / mag) as f32, (s.vz / mag) as f32).normalize_or_zero();
        if dir.length_squared() < 0.25 {
            continue;
        }
        let nx = x_scale.map(s.x).clamp(0.0, 1.0);
        let ny = y_scale.map(s.y).clamp(0.0, 1.0);
        let nz = z_scale.map(s.z).clamp(0.0, 1.0);
        let center = box_size.to_world(nx, ny, nz);
        let t = ((mag - m_min) / m_span).clamp(0.0, 1.0) as f32;
        let length = len_lo + t * (len_hi - len_lo);
        let thickness = (length * 0.64).clamp(0.20, 0.62);
        // 箭体沿采样点前后居中排布，观感整齐不越界
        let origin = center - dir * (length * 0.44);
        let color = color_scale.sample(t);
        arrows.push(SolvedVector3D {
            index: i,
            coords: (s.x, s.y, s.z),
            vector: (s.vx, s.vy, s.vz),
            magnitude: mag,
            origin,
            direction: dir,
            length,
            thickness,
            color,
            label: s.label.clone(),
        });
    }

    VectorField3DLayout {
        arrows,
        x_scale,
        y_scale,
        z_scale,
        x_ticks,
        y_ticks,
        z_ticks,
        magnitude_range: (m_min, m_max),
    }
}

type Vector3DSelectFn = Rc<dyn Fn(usize, &Vector3DSample)>;

/// 3D 向量场 / 流场箭头图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct VectorField3DChart {
    samples: Vec<Vector3DSample>,
    x_axis: Axis3DOptions,
    y_axis: Axis3DOptions,
    z_axis: Axis3DOptions,
    title: Option<String>,
    subtitle: Option<String>,
    magnitude_title: Option<String>,
    unit: String,
    color_scale: Option<ColorScale>,
    box_size: BoxSize3D,
    length_range: (f32, f32),
    show_toolbar: bool,
    show_colorbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    on_select: Option<Vector3DSelectFn>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 由 [`Vector3DSample`] 采样集合构造 3D 向量场 / 流场图。
pub fn vector_field_3d(samples: impl Into<Vec<Vector3DSample>>) -> VectorField3DChart {
    VectorField3DChart::new(samples)
}

impl VectorField3DChart {
    /// 创建 3D 向量场图构建器。
    pub fn new(samples: impl Into<Vec<Vector3DSample>>) -> Self {
        Self {
            samples: samples.into(),
            x_axis: Axis3DOptions::new(),
            y_axis: Axis3DOptions::new(),
            z_axis: Axis3DOptions::new(),
            title: None,
            subtitle: None,
            magnitude_title: None,
            unit: String::new(),
            color_scale: None,
            box_size: BoxSize3D::new(4.4, 3.0, 4.4),
            length_range: (0.24, 0.62),
            show_toolbar: true,
            show_colorbar: true,
            height: 430.0,
            state: None,
            tooltip_view: None,
            tooltip_style: Style::new(),
            root_style: None,
            on_select: None,
            after: Vec::new(),
        }
    }

    /// 按规则三维网格 `(nx × ny × nz)` 与向量场函数 `f(x, y, z) -> (vx, vy, vz)` 快速采样构造 3D 向量场图。
    pub fn from_fn(
        x_range: (f64, f64),
        y_range: (f64, f64),
        z_range: (f64, f64),
        nx: usize,
        ny: usize,
        nz: usize,
        mut f: impl FnMut(f64, f64, f64) -> (f64, f64, f64),
    ) -> Self {
        let nx = nx.max(2);
        let ny = ny.max(2);
        let nz = nz.max(2);
        let mut samples = Vec::with_capacity(nx * ny * nz);
        for iz in 0..nz {
            let z = z_range.0 + (z_range.1 - z_range.0) * (iz as f64 / (nz - 1) as f64);
            for iy in 0..ny {
                let y = y_range.0 + (y_range.1 - y_range.0) * (iy as f64 / (ny - 1) as f64);
                for ix in 0..nx {
                    let x = x_range.0 + (x_range.1 - x_range.0) * (ix as f64 / (nx - 1) as f64);
                    let (vx, vy, vz) = f(x, y, z);
                    samples.push(Vector3DSample::new(x, y, z, vx, vy, vz));
                }
            }
        }
        Self::new(samples)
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

    /// 配置 X 轴。
    pub fn x_axis(mut self, axis: Axis3DOptions) -> Self {
        self.x_axis = axis;
        self
    }

    /// 配置 Y 轴。
    pub fn y_axis(mut self, axis: Axis3DOptions) -> Self {
        self.y_axis = axis;
        self
    }

    /// 配置 Z 轴。
    pub fn z_axis(mut self, axis: Axis3DOptions) -> Self {
        self.z_axis = axis;
        self
    }

    /// 设置模长指标名与单位（用于色条与悬停读数）。
    pub fn magnitude_label(mut self, title: impl Into<String>, unit: impl Into<String>) -> Self {
        self.magnitude_title = Some(title.into());
        self.unit = unit.into();
        self
    }

    /// 设置连续 Oklab 色阶（默认采用热力色阶）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置三维数据盒体尺寸。
    pub fn box_size(mut self, width: f32, height: f32, depth: f32) -> Self {
        self.box_size = BoxSize3D::new(width, height, depth);
        self
    }

    /// 设置最小与最大箭头长度（世界单位，默认 `(0.24, 0.62)`）。
    pub fn arrow_length_range(mut self, min_len: f32, max_len: f32) -> Self {
        self.length_range = (min_len, max_len);
        self
    }

    /// 控制是否显示右上角视角预设工具条。
    pub fn show_toolbar(mut self, show: bool) -> Self {
        self.show_toolbar = show;
        self
    }

    /// 控制是否显示右下角连续模长色阶标尺。
    pub fn show_colorbar(mut self, show: bool) -> Self {
        self.show_colorbar = show;
        self
    }

    /// 设置 3D 视口逻辑高度（默认 `430.0`）。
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

    /// 注册单击选中单个矢量采样点回调。
    pub fn on_select(mut self, f: impl Fn(usize, &Vector3DSample) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    /// 构建 3D 向量场图元素。
    pub fn build(self) -> Element {
        let dark = palette().background.is_dark() || aureole::appearance() == Appearance::Dark;
        let scale = self.color_scale.unwrap_or_else(ColorScale::thermal);
        let layout = solve_vector_field3d(
            &self.samples,
            &self.x_axis,
            &self.y_axis,
            &self.z_axis,
            self.box_size,
            self.length_range,
            &scale,
        );

        let state = self.state.unwrap_or_else(|| Chart3DState::with_box(self.box_size));
        state.set_default_orbit(self.box_size.center(), 0.74, 0.42, self.box_size.default_distance());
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

        let arrow_mesh = scene.add_mesh(build_arrow_mesh());
        let arrow_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, false));
        let arrow_node = scene.add_mesh_node("charts3d:vector-arrows", arrow_mesh, arrow_mat, Transform3D::IDENTITY);

        let instances: Vec<InstanceData> = layout
            .arrows
            .iter()
            .map(|a| {
                InstanceData::new(Transform3D {
                    translation: a.origin,
                    rotation: quat_from_y_to(a.direction),
                    scale: Vec3::new(a.thickness, a.length, a.thickness),
                })
                .with_color(to_linear(a.color))
            })
            .collect();
        scene.set_instances(arrow_node, instances);

        let arrows_rc = Rc::new(layout.arrows);
        let samples_rc = Rc::new(self.samples);
        let mag_title = self.magnitude_title.clone().unwrap_or_else(|| "模长 |v|".to_owned());
        let unit = self.unit;

        let hover_arrows = Rc::clone(&arrows_rc);
        let unit_h = unit.clone();
        let mag_title_h = mag_title.clone();
        let on_hover_hit: HoverHitFn = Rc::new(move |hit, anchor| {
            let h = hit?;
            if h.node != arrow_node {
                return None;
            }
            let idx = h.instance?;
            let a = hover_arrows.get(idx)?;
            let title = a.label.clone().unwrap_or_else(|| {
                format!(
                    "({}, {}, {})",
                    format_compact_number(a.coords.0),
                    format_compact_number(a.coords.1),
                    format_compact_number(a.coords.2)
                )
            });
            Some(ChartHover {
                title,
                x_value: a.magnitude,
                anchor,
                items: vec![
                    ChartHoverItem {
                        series_index: 0,
                        name: mag_title_h.clone(),
                        color: a.color,
                        value: a.magnitude,
                        formatted_value: format!("{}{}", format_compact_number(a.magnitude), unit_h),
                        point: anchor,
                        point_label: None,
                    },
                    ChartHoverItem {
                        series_index: 1,
                        name: "方向矢量".to_owned(),
                        color: a.color,
                        value: a.vector.0,
                        formatted_value: format!(
                            "({:.2}, {:.2}, {:.2})",
                            a.vector.0, a.vector.1, a.vector.2
                        ),
                        point: anchor,
                        point_label: None,
                    },
                ],
            })
        });

        let click_arrows = Rc::clone(&arrows_rc);
        let on_select = self.on_select;
        let on_click_hit: Option<ClickHitFn> = Some(Rc::new(move |hit: Option<PickHit>| {
            if let Some(h) = hit
                && h.node == arrow_node
                && let Some(idx) = h.instance
                && let Some(a) = click_arrows.get(idx)
            {
                state.selected.set(Some(a.index));
                if let Some(ref cb) = on_select
                    && let Some(raw) = samples_rc.get(a.index)
                {
                    cb(a.index, raw);
                }
            } else {
                state.selected.set(None);
            }
        }));

        let colorbar = self.show_colorbar.then(|| ColorBarSpec {
            scale,
            min_label: format!("{}{}", format_compact_number(layout.magnitude_range.0), unit),
            max_label: format!("{}{}", format_compact_number(layout.magnitude_range.1), unit),
            title: self.magnitude_title,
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

impl View for VectorField3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for VectorField3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
