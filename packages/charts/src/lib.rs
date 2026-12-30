//! Aureole 的官方数据图表包（`aureole-charts`）：零第三方运行时依赖，全部构建在门面 `aureole` 公开画布与主题接口之上。
//!
//! ## 核心能力
//! - **全谱系十余种专业二维图型与组合图**：
//!   - 直角坐标系（[`Chart`]）：折线（直线 / 单调平滑 / 阶梯）、面积（含堆叠与 100% 堆叠）、柱状 / 横向条形（分组 / 堆叠 / 正负 / 圆角柱头 / 底轨）、散点 / 气泡、金融 K 线（[`OhlcPoint`] + [`moving_average`] 均线）与统计箱线图（[`BoxPlotPoint`] + Tukey 异常值），可自由混搭并支持双 Y 轴与框选缩放；
//!   - 比例与多维图型：饼图 / 环形图（[`PieChart`]）、南丁格尔玫瑰图（[`RoseChart`]，支持面积/半径双映射与双列防碰撞引导线）、雷达图（[`RadarChart`]）、热力图（[`HeatmapChart`]，Oklab 感知均匀 [`ColorScale`]）、仪表盘（[`GaugeChart`]）、转化漏斗图（[`FunnelChart`]）与迷你趋势图（[`Sparkline`]）；
//!   - 层级、流向与财务拆解图型：矩形树图（[`TreemapChart`]，Squarified 黄金纵横比切片 + 点击下钻与面包屑导航）、旭日图（[`SunburstChart`]，复用 [`HierarchyNode`] 树形模型 + 中心圆盘一键返回上级）、桑基图（[`SankeyChart`]，多列拓扑 + Barycenter 交叉最小化 + 双向路径追溯高亮）与瀑布图（[`WaterfallChart`]，自动累计阶梯与水平虚线连接桥）；
//! - **双层画布零重绘与大数据降采样**：底层数据画布与顶层交互覆盖画布彻底隔离，指针扫过十字准星、框选区间与 Tooltip 时底层 **0 重绘**；海量时序数据自动执行可见窗口二分切片与 LTTB 降采样；
//! - **无头交互、多图联动与矢量导出**：完整公开比例尺（[`scale`]）、排版求解（[`layout`]）、无头交互状态与多图同步句柄（[`ChartSync`]），支持滚轮缩放、框选放大、拖拽平移、底部全景缩略滑块、图例显隐/强调、键盘无障碍遍历，以及全部图型的纯矢量 `.svg` 导出（`state.export_svg()`）；
//! - **三层外观定制**：公开 [`parts`] 部位自动联动当前 [`Theme`](aureole::Theme) 与 `aureole-theme` 的 `Look`（浅深色、强调色、圆角、大小档位），并支持实例局部样式、自定义 `.tooltip_view(..)` 与 `.overlay_draw(..)`。
//!
//! ```no_run
//! use aureole::prelude::*;
//! use aureole_charts::prelude::*;
//!
//! let view = chart([
//!     Series::area_values("访问量", [120.0, 185.0, 162.0, 240.0, 310.0, 295.0]).curve(CurveStyle::Smooth),
//!     Series::line_values("转化数", [32.0, 48.0, 41.0, 66.0, 88.0, 82.0]).curve(CurveStyle::Smooth),
//! ])
//! .title("近六月趋势")
//! .x_axis(AxisOptions::category(["1月", "2月", "3月", "4月", "5月", "6月"]))
//! .height(260);
//! ```

#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub(crate) mod anim;
pub mod cartesian;
#[cfg(feature = "3d")]
pub mod chart3d;
pub mod color_scale;
pub mod curve;
pub mod data;
pub mod export;
mod frame;
pub mod funnel;
pub mod gauge;
pub mod heatmap;
pub mod layout;
pub mod legend;
pub mod parts;
pub mod pie;
pub mod radar;
pub mod rose;
pub mod sankey;
pub mod scale;
pub mod sparkline;
pub mod state;
pub mod sunburst;
pub mod tooltip;
pub mod treemap;
pub mod waterfall;
pub mod zoom;

pub use cartesian::{Chart, IntoSeriesSource, OverlayDrawFn, chart};
#[cfg(feature = "3d")]
pub use chart3d::{
    Axis3DOptions, Bar3DChart, Bar3DItem, Bar3DLayout, BoxSize3D, Chart3DState, Globe3DChart, Globe3DLayout, GlobeArc,
    GlobePoint, Line3DChart, Line3DLayout, Line3DPoint, Line3DSeries, Pie3DChart, Pie3DLayout, Pie3DSlice,
    Ribbon3DChart, Ribbon3DLayout, Ribbon3DSeries, Scatter3DChart, Scatter3DLayout, Scatter3DPoint, Scatter3DSeries,
    SolvedBar3D, SolvedGlobeArc, SolvedGlobePoint, SolvedLine3DPoint, SolvedLine3DSeries, SolvedPie3DSlice,
    SolvedRibbon3DSeries, SolvedScatter3DPoint, SolvedVector3D, Surface3DChart, Surface3DGrid, Surface3DLayout, Tick3D,
    Vector3DSample, VectorField3DChart, VectorField3DLayout, bar_3d, bar_3d_matrix, donut_3d, globe_3d,
    lat_lon_to_unit_vec, line_3d, pie_3d, ribbon_3d, scatter_3d, solve_bar3d, solve_globe3d, solve_line3d, solve_pie3d,
    solve_ribbon3d, solve_scatter3d, solve_surface3d, solve_vector_field3d, surface_3d, vector_field_3d,
};
pub use color_scale::ColorScale;
pub use data::{
    AxisOptions, AxisKind, BoxPlotPoint, CurveStyle, DataPoint, MarkArea, MarkAxis, MarkLine, OhlcPoint, PieSlice,
    Series, SeriesKind, StackMode, StackedSpan, TickFormatter, YAxisSlot, compute_stacked_spans, downsample_lttb,
    moving_average, visible_slice_indices,
};
pub use export::{SvgBuilder, export_cartesian_svg, export_pie_svg};
pub use funnel::{
    FunnelAlign, FunnelChart, FunnelLayout, FunnelOverlayDrawFn, FunnelSort, FunnelStage, FunnelStageLayout,
    IntoFunnelSource, export_funnel_svg, funnel_chart, solve_funnel,
};
pub use gauge::{
    GaugeCenterViewFn, GaugeChart, GaugeLayout, GaugeOverlayDrawFn, GaugePointer, GaugeSegment, IntoGaugeValue,
    export_gauge_svg, gauge_chart, solve_gauge,
};
pub use heatmap::{
    HeatmapCell, HeatmapCellRect, HeatmapChart, HeatmapLayout, HeatmapOverlayDrawFn, IntoHeatmapSource,
    export_heatmap_svg, heatmap_chart, solve_heatmap,
};
pub use layout::{CartesianLayout, PieLayout, PieSectorLayout, PlotRect, ResolvedScale, solve_cartesian, solve_pie};
pub use legend::{LegendEntry, LegendPosition, build_legend};
pub use parts::ChartPalette;
pub use pie::{IntoPieSource, PieChart, donut_chart, pie_chart};
pub use radar::{
    IntoRadarSource, RadarChart, RadarIndicator, RadarLayout, RadarOverlayDrawFn, RadarSeries, RadarShape,
    export_radar_svg, radar_chart, solve_radar,
};
pub use rose::{
    RoseChart, RoseLayout, RoseMode, RoseOverlayDrawFn, RosePetalLayout, export_rose_svg, rose_chart, solve_rose,
};
pub use sankey::{
    IntoSankeyLinks, SankeyChart, SankeyHit, SankeyLayout, SankeyLink, SankeyLinkLayout, SankeyNode, SankeyNodeLayout,
    SankeyOverlayDrawFn, export_sankey_svg, sankey_chart, solve_sankey,
};
pub use scale::{
    AxisTick, BandScale, LinearScale, LogScale, TimeScale, format_compact_number, format_precise_number,
    format_timestamp, nice_number,
};
pub use sparkline::{IntoSparkSource, Sparkline, SparklineKind, sparkline};
pub use state::{
    ChartHover, ChartHoverItem, ChartState, ChartSync, FunnelState, GaugeState, HeatmapState, PieState, RadarState,
    RoseState, SankeyState, SunburstState, TreemapState, WaterfallState,
};
pub use sunburst::{
    SunburstChart, SunburstHit, SunburstLayout, SunburstOverlayDrawFn, SunburstSector, export_sunburst_svg,
    solve_sunburst, sunburst_chart,
};
pub use tooltip::{TooltipViewFn, default_tooltip_card};
pub use treemap::{
    HierarchyNode, IntoHierarchySource, TreemapChart, TreemapLayout, TreemapOverlayDrawFn, TreemapTile,
    export_treemap_svg, solve_treemap, treemap_chart,
};
pub use waterfall::{
    IntoWaterfallSource, WaterfallBarLayout, WaterfallBridge, WaterfallChart, WaterfallItem, WaterfallKind,
    WaterfallLayout, WaterfallOverlayDrawFn, export_waterfall_svg, solve_waterfall, waterfall_chart,
};

/// 常用图表类型与构造函数一次导入（与 `aureole::prelude::*`、`aureole_kit::prelude::*` 无命名冲突）。
pub mod prelude {
    pub use crate::{
        AxisOptions, AxisKind, BandScale, BoxPlotPoint, CartesianLayout, Chart, ChartHover, ChartHoverItem,
        ChartPalette, ChartState, ChartSync, ColorScale, CurveStyle, DataPoint, FunnelAlign, FunnelChart, FunnelLayout,
        FunnelSort, FunnelStage, FunnelState, GaugeChart, GaugeLayout, GaugePointer, GaugeSegment, GaugeState,
        HeatmapCell, HeatmapChart, HeatmapLayout, HeatmapState, HierarchyNode, LegendPosition, LinearScale, LogScale,
        MarkArea, MarkAxis, MarkLine, OhlcPoint, PieChart, PieLayout, PieSlice, PieState, PlotRect, RadarChart,
        RadarIndicator, RadarLayout, RadarSeries, RadarShape, RadarState, RoseChart, RoseLayout, RoseMode, RoseState,
        SankeyChart, SankeyLayout, SankeyLink, SankeyNode, SankeyState, Series, SeriesKind, Sparkline, SparklineKind,
        StackMode, SunburstChart, SunburstLayout, SunburstState, SvgBuilder, TimeScale, TreemapChart, TreemapLayout,
        TreemapState, WaterfallChart, WaterfallItem, WaterfallKind, WaterfallLayout, WaterfallState,
        YAxisSlot, chart, donut_chart, funnel_chart, gauge_chart, heatmap_chart, moving_average, pie_chart,
        radar_chart, rose_chart, sankey_chart, sparkline, sunburst_chart, treemap_chart, waterfall_chart,
    };
    #[cfg(feature = "3d")]
    pub use crate::chart3d::{
        Axis3DOptions, Bar3DChart, Bar3DItem, Bar3DLayout, BoxSize3D, Chart3DState, Globe3DChart, Globe3DLayout,
        GlobeArc, GlobePoint, Line3DChart, Line3DLayout, Line3DPoint, Line3DSeries, OrbitCamera, Pie3DChart,
        Pie3DLayout, Pie3DSlice, Ribbon3DChart, Ribbon3DLayout, Ribbon3DSeries, Scatter3DChart, Scatter3DLayout,
        Scatter3DPoint, Scatter3DSeries, Scene3D, ShadingMode, Surface3DChart, Surface3DGrid, Surface3DLayout, Tick3D,
        Vec3, Vector3DSample, VectorField3DChart, VectorField3DLayout, ViewPreset, bar_3d, bar_3d_matrix, donut_3d,
        globe_3d, lat_lon_to_unit_vec, line_3d, pie_3d, ribbon_3d, scatter_3d, solve_bar3d, solve_globe3d,
        solve_line3d, solve_pie3d, solve_ribbon3d, solve_scatter3d, solve_surface3d, solve_vector_field3d, surface_3d,
        vector_field_3d,
    };
}
