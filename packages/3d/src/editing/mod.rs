//! 可编辑半边网格（[`EditMesh`]）：支持任意多边形面、开放边界、面角贴图坐标与常用建模拓扑操作。
//!
//! 按职责拆分为：
//! - `mesh.rs`：带世代号的稳定句柄、半边拓扑存储、底层增删与边界重连；
//! - `primitives.rs`：拓扑不变量全面校验与多边形基础几何体构造；
//! - `convert.rs`：与 [`crate::MeshData`] 的互转（顶点焊接、凸面扇形/凹面耳切三角化、按角度平滑组）；
//! - `query.rs`：边环、边圈、顶点/边/面邻接查询、流形检查与欧拉示性数；
//! - `ops_extrude.rs` / `ops_inset_bridge.rs`：面/边/点挤出、内插面与边环桥接；
//! - `ops_bevel.rs` / `ops_subdivide.rs`：边倒角/圆角、环切与 Catmull–Clark / 线性细分；
//! - `ops_clean.rs` / `ops_dissolve.rs`：按距离合并、溶解边/点、删除、翻转法线、三角化与统一朝外法线；
//! - `selection.rs` / `select_tool.rs`：元素选择（点/边/面）、按面加速树、框选、编辑笼子与交互工具；
//! - `snap.rs` / `measure.rs`：三维吸附系统、吸附标记与距离/角度/面积测量工具。

pub(crate) mod cage;
mod convert;
pub(crate) mod deform;
mod measure;
mod mesh;
mod modifier;
mod ops_bevel;
mod ops_clean;
mod ops_dissolve;
mod ops_extrude;
mod ops_inset_bridge;
mod ops_subdivide;
mod primitives;
mod preview;
mod query;
mod select_tool;
mod selection;
mod snap;
mod spatial;

use std::fmt;

pub use measure::{MeasureMode, MeasureOptions, MeasureTool, MeasureUnit, Measurement};
pub(crate) use measure::{MAX_MEASURE_ANCHORS, measure_anchor_badge};
pub use mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId};
pub use modifier::Subdivision;
pub(crate) use modifier::{EditAction, EditSource, EvaluatedMesh, FaceMap};
pub use select_tool::ElementSelectTool;
pub use selection::{BoxSelectFilter, EditCageStyle, EditMeshBvh, ElementHit, ElementHitKind, ElementMode, ElementSelection};
pub use snap::{SnapHit, SnapKind, SnapOptions, SnapSource, SnapSubject, SnapTargets, Snapper, build_snap_marker};
#[cfg(feature = "gizmo")]
pub(crate) use snap::{OVERLAY_SLOT_SNAP, show_snap_marker};

/// 网格编辑操作的错误类型。
///
/// 任何编辑方法返回 `Err` 时，都会保证原 [`EditMesh`] 的拓扑、坐标、编号与贴图坐标完全保持原样。
#[derive(Clone, Debug, PartialEq)]
pub enum EditError {
    /// 网格被删除或换成了不可编辑的资源
    MissingMesh,
    /// 计算期间网格发生了修改、请求被取消或被新请求替代
    Superseded,
    /// 传入了无效或已删除的顶点编号
    InvalidVertex(VertId),
    /// 传入了无效或已删除的边编号
    InvalidEdge(EdgeId),
    /// 传入了无效或已删除的面编号
    InvalidFace(FaceId),
    /// 传入了无效或已删除的半边编号
    InvalidHalfEdge(HalfEdgeId),
    /// 选中的元素集合为空
    EmptySelection,
    /// 操作参数不合法（如非有限浮点数、非正厚度/宽度、段数为 0 或规模超限）
    InvalidParameter(&'static str),
    /// 面顶点数不足（少于 3 个）或存在重复顶点
    DegenerateFace,
    /// 操作会产生非流形边（同一条边连接超过两个面）或重复边
    NonManifold(String),
    /// 拓扑前提不满足（例如桥接非边界边环、环切不在四边形带上或溶解会产生退化面）
    InvalidTopology(String),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingMesh => write!(f, "没有可编辑的网格"),
            Self::Superseded => write!(f, "求值已取消或源网格已改变"),
            Self::InvalidVertex(id) => write!(f, "顶点编号无效或已删除：{id:?}"),
            Self::InvalidEdge(id) => write!(f, "边编号无效或已删除：{id:?}"),
            Self::InvalidFace(id) => write!(f, "面编号无效或已删除：{id:?}"),
            Self::InvalidHalfEdge(id) => write!(f, "半边编号无效或已删除：{id:?}"),
            Self::EmptySelection => write!(f, "选中的元素集合为空"),
            Self::InvalidParameter(msg) => write!(f, "参数无效：{msg}"),
            Self::DegenerateFace => write!(f, "退化面：至少需要 3 个互不相同的顶点"),
            Self::NonManifold(msg) => write!(f, "非流形拓扑冲突：{msg}"),
            Self::InvalidTopology(msg) => write!(f, "拓扑前提不满足：{msg}"),
        }
    }
}

impl std::error::Error for EditError {}

/// 将 [`EditMesh`] 转换为渲染用 [`crate::MeshData`] 时的法线计算方式
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NormalMode {
    /// 平面着色：每个面使用各自的面法线（硬边）
    Flat,
    /// 全局平滑：按共享顶点面积加权平均相邻面法线
    Smooth,
    /// 按二面角自动划分平滑组：相邻面法线夹角不超过阈值（弧度）时平滑，超过时拆分为硬边
    ByAngle(f32),
}

impl NormalMode {
    /// 按角度（度数，例如 `35.0`）构造 [`Self::ByAngle`]
    pub fn by_angle_deg(degrees: f32) -> Self {
        Self::ByAngle(degrees.to_radians())
    }
}

impl Default for NormalMode {
    fn default() -> Self {
        Self::by_angle_deg(35.0)
    }
}

/// 细分算法模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubdivideMode {
    /// Catmull–Clark 平滑细分（按面点、边点与加权顶点平滑曲面，输出全四边形网格）
    #[default]
    CatmullClark,
    /// 线性细分（在面心与边中点插入新顶点，保持原顶点位置不变）
    Linear,
}

/// 删除操作的目标元素类型（点、边或面）
#[derive(Clone, Copy, Debug)]
pub enum DeleteMode<'a> {
    /// 删除指定顶点，连带删除依附于它们的边和面
    Vertices(&'a [VertId]),
    /// 删除指定边，连带删除依附于它们的面
    Edges(&'a [EdgeId]),
    /// 删除指定面，移除面后不再依附于任何面的边一并清理
    Faces(&'a [FaceId]),
}

/// 挤出操作（面、边或点）的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtrudeResult {
    /// 新建的顶点编号
    pub vertices: Vec<VertId>,
    /// 新建的边编号
    pub edges: Vec<EdgeId>,
    /// 新建的主体面编号（面挤出时为新的顶面，边挤出时为挤出的新面，点挤出时为空）
    pub faces: Vec<FaceId>,
    /// 面挤出时沿选区边界新建的侧壁面编号
    pub side_faces: Vec<FaceId>,
}

/// 内插面操作的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InsetResult {
    /// 新建的内环顶点编号
    pub vertices: Vec<VertId>,
    /// 新建的内侧面编号
    pub inner_faces: Vec<FaceId>,
    /// 新建的外圈过渡面编号
    pub border_faces: Vec<FaceId>,
}

/// 边倒角/圆角操作的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BevelResult {
    /// 新建的顶点编号
    pub vertices: Vec<VertId>,
    /// 新建的倒角/圆角条带面编号
    pub strip_faces: Vec<FaceId>,
    /// 多条倒角边交汇处新建的角面编号
    pub corner_faces: Vec<FaceId>,
}

/// 环切操作的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoopCutResult {
    /// 环切在交叉边上新建的顶点编号
    pub vertices: Vec<VertId>,
    /// 环切产生的新切缝边编号
    pub cut_edges: Vec<EdgeId>,
    /// 切分后产生的新面编号
    pub faces: Vec<FaceId>,
}

/// 细分操作的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubdivideResult {
    /// 细分后的全部面编号
    pub faces: Vec<FaceId>,
    /// 细分后的顶点数
    pub vertex_count: usize,
    /// 细分后的边数
    pub edge_count: usize,
}

/// 按距离合并顶点的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeResult {
    /// 被合并消去的顶点数
    pub merged_vertices: usize,
    /// 因顶点重合退化而被清理的面数
    pub removed_faces: usize,
}

/// 溶解边或溶解顶点的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DissolveResult {
    /// 合并后新建的面编号
    pub merged_faces: Vec<FaceId>,
    /// 被移除的边数量
    pub removed_edges: usize,
    /// 被移除的顶点数量
    pub removed_vertices: usize,
}

/// 删除元素操作的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeleteResult {
    /// 删除的顶点数
    pub removed_vertices: usize,
    /// 删除的边数
    pub removed_edges: usize,
    /// 删除的面数
    pub removed_faces: usize,
}

/// 桥接两条边环的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeResult {
    /// 新建的桥接四边形面编号
    pub faces: Vec<FaceId>,
    /// 新建的横向连接边编号
    pub edges: Vec<EdgeId>,
}
