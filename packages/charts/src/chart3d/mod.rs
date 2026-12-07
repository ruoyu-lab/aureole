//! 官方图表包（`aureole-charts`）的 3D 数据可视化模块（需启用 `features = ["3d"]`）：
//! 直接构建在官方 [`aureole_3d`] 零拷贝 GPU PBR 渲染引擎之上，共享 Oklab 色阶、比例尺、主题色板、
//! 120Hz 智能避障 Tooltip 与三层定制体系。
//!
//! ## 已内置的 8 种 3D 图型
//! - **核心分析图型（第一批）**：[`Bar3DChart`]（3D 柱状矩阵）、[`Scatter3DChart`]（3D 散点/气泡）、
//!   [`Surface3DChart`]（3D 光滑曲面）、[`Line3DChart`]（3D 空间折线/轨迹）；
//! - **进阶与展示图型（第二批）**：[`Globe3DChart`]（3D 地球飞线与热柱）、[`Pie3DChart`]（3D 立体饼/环形图）、
//!   [`Ribbon3DChart`]（3D 频谱瀑布/层叠带状图）、[`VectorField3DChart`]（3D 向量场/流场箭头图）。

mod bar3d;
mod core;
mod globe3d;
mod line3d;
mod pie3d;
mod ribbon3d;
mod scatter3d;
mod surface3d;
mod vector3d;

pub use aureole_3d::{OrbitCamera, Scene3D, ShadingMode, Vec3, ViewPreset};
pub use bar3d::{Bar3DChart, Bar3DItem, Bar3DLayout, SolvedBar3D, bar_3d, bar_3d_matrix, solve_bar3d};
pub use core::{Axis3DOptions, BoxSize3D, Chart3DState, Tick3D};
pub use globe3d::{
    Globe3DChart, Globe3DLayout, GlobeArc, GlobePoint, SolvedGlobeArc, SolvedGlobePoint, globe_3d,
    lat_lon_to_unit_vec, solve_globe3d,
};
pub use line3d::{
    Line3DChart, Line3DLayout, Line3DPoint, Line3DSeries, SolvedLine3DPoint, SolvedLine3DSeries, line_3d,
    solve_line3d,
};
pub use pie3d::{Pie3DChart, Pie3DLayout, Pie3DSlice, SolvedPie3DSlice, donut_3d, pie_3d, solve_pie3d};
pub use ribbon3d::{Ribbon3DChart, Ribbon3DLayout, Ribbon3DSeries, SolvedRibbon3DSeries, ribbon_3d, solve_ribbon3d};
pub use scatter3d::{
    Scatter3DChart, Scatter3DLayout, Scatter3DPoint, Scatter3DSeries, SolvedScatter3DPoint, scatter_3d,
    solve_scatter3d,
};
pub use surface3d::{Surface3DChart, Surface3DGrid, Surface3DLayout, solve_surface3d, surface_3d};
pub use vector3d::{
    SolvedVector3D, Vector3DSample, VectorField3DChart, VectorField3DLayout, solve_vector_field3d, vector_field_3d,
};
