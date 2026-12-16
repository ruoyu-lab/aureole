//! 场景资源句柄、节点配置、剖切与选中轮廓样式定义（由 `scene` 拆出，保持主文件聚焦场景状态与变更方法）。

use std::sync::Arc;

use aureole::Color;

#[cfg(doc)]
use super::Scene3D;
use crate::lines::{LineStyle, PointStyle};
use crate::math::{Aabb, DVec3, Mat4, Transform3D, Vec2, Vec3};

/// 网格资源编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MeshId(pub u32);

/// 材质资源编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MaterialId(pub u32);

/// 2D 纹理资源编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextureId(pub u32);

/// 场景节点编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

/// 独立实例批次编号（[`Scene3D::add_instances`]）：
/// 一个实例批次在场景里是单个对象，可高效承载成千上万份同网格同材质的变换实例
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstancesId(pub u32);

/// GPU ID 拾取与运动历史缓冲中用于区分独立实例批次编号与普通节点编号的标志位
pub(crate) const INSTANCE_BATCH_ID_BIT: u32 = 0x4000_0000;

/// 骨骼蒙皮定义编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SkinId(pub u32);

/// 线段集编号（[`Scene3D::add_lines`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinesId(pub u32);

/// 点集编号（[`Scene3D::add_points`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PointsId(pub u32);

/// 自定义着色器编号（[`Scene3D::add_shader`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShaderId(pub u32);

/// 骨骼蒙皮绑定定义：将网格节点关联到一组骨骼节点与逆绑定矩阵（遵循 glTF 2.0 蒙皮规范）
#[derive(Clone, Debug)]
pub struct Skin3D {
    /// 按骨骼索引排列的骨架场景节点列表
    pub joints: Vec<NodeId>,
    /// 每根骨骼对应的逆绑定矩阵（`Inverse Bind Matrix`，长度不足时自动补单位阵）
    pub inverse_bind_matrices: Vec<Mat4>,
}

/// GPU 实例化绘制中的单个实例属性（世界变换 + 实例乘色）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstanceData {
    /// 实例局部/世界变换
    pub transform: Transform3D,
    /// 实例线性乘色（与材质基础色相乘，默认全白）
    pub color: [f32; 4],
    /// 用材质贴图里的第几块（[`crate::Material3D::with_tile_grid`] 分的格子，从左上角起逐行数，到 [`Self::MAX_TILE`]）。
    /// 材质没有分格子时不起作用
    pub tile: u16,
}

impl InstanceData {
    /// [`Self::tile`] 最大的编号
    pub const MAX_TILE: u16 = (1 << 13) - 1;

    /// 按变换构造纯白实例
    pub fn new(transform: Transform3D) -> Self {
        Self { transform, color: [1.0, 1.0, 1.0, 1.0], tile: 0 }
    }

    /// 链式设置用贴图里的第几块（精灵图的一帧、一种图块），见 [`Self::tile`]
    pub fn with_tile(mut self, tile: u16) -> Self {
        self.tile = tile.min(Self::MAX_TILE);
        self
    }

    /// 链式设置实例线性颜色
    pub fn with_color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }
}

/// 动态网格的局部顶点更新切片（仅上传变动区间，120Hz 建模/变形零重建）
#[derive(Clone, Debug)]
pub(crate) struct VertexRangeWrite {
    pub(crate) seq: u64,
    pub(crate) first_vertex: u32,
    /// 写的是自定义顶点数据（`false` 是顶点本身）
    pub(crate) custom: bool,
    pub(crate) bytes: Arc<[u8]>,
}

/// 节点多级距离细节层次（LOD）配置：相机距离达到或超过 `min_distance` 时自动切换至对应简化网格
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodLevel {
    /// 触发该简化档位的最小相机距离（世界单位）
    pub min_distance: f32,
    /// 该距离档位使用的网格句柄
    pub mesh: MeshId,
}

impl LodLevel {
    /// 构造一个距离细节档位
    pub fn new(min_distance: f32, mesh: MeshId) -> Self {
        Self { min_distance: min_distance.max(0.0), mesh }
    }
}

/// 单个场景最多同时生效的剖切平面数量
pub const MAX_CLIP_PLANES: usize = 6;
/// 渲染通道内部可容纳的最大剖切平面数（6 个用户剖切平面 + 剖切盒的 6 个面）
pub(crate) const MAX_GPU_CLIP_PLANES: usize = 12;

/// 剖切平面：平面方程 `normal · p = distance`，保留 `normal · p < distance` 的一侧（坐标相对场景原点）。
///
/// 设置 [`Self::cap`] 后，光栅路径通过模板缓冲在剖口处填充实心颜色，路径追踪路径将剖口作为漫反射面着色。
/// **剖面盖只对闭合网格有意义**；开放曲面或非流形网格无法稳定区分内外，建议保持 `cap: None`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipPlane {
    /// 平面法线（指向被剖掉的一侧；求值时会自动归一化，零向量时该平面不生效）
    pub normal: Vec3,
    /// 平面方程 `normal · p = distance` 中的常数项
    pub distance: f32,
    /// 剖面盖的颜色（`None` 不画盖；只对闭合网格有意义）
    pub cap: Option<Color>,
}

impl ClipPlane {
    /// 构造一个不画剖面盖的剖切平面（保留 `normal · p < distance` 的一侧）
    pub fn new(normal: Vec3, distance: f32) -> Self {
        Self { normal, distance, cap: None }
    }

    /// 链式设置剖面盖的颜色（只对闭合网格有意义）
    pub fn with_cap(mut self, color: Color) -> Self {
        self.cap = Some(color);
        self
    }
}

/// 剖切盒：保留盒子内部的几何体（坐标相对场景原点），支持轴对齐或带旋转/平移/缩放变换。
///
/// 设置 [`Self::cap`] 后可在盒子六个剖面上填充实心盖色；**剖面盖只对闭合网格有意义**。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipBox {
    /// 盒子在局部空间中的最小角
    pub min: Vec3,
    /// 盒子在局部空间中的最大角
    pub max: Vec3,
    /// 盒子从局部空间到场景空间（相对场景原点）的变换（默认单位变换即轴对齐盒）
    pub transform: Transform3D,
    /// 盒子六个剖面的盖色（`None` 不画盖；只对闭合网格有意义）
    pub cap: Option<Color>,
}

impl ClipBox {
    /// 构造轴对齐剖切盒（自动整理每轴最小/最大角）
    pub fn from_min_max(min: Vec3, max: Vec3) -> Self {
        Self { min: min.min(max), max: min.max(max), transform: Transform3D::IDENTITY, cap: None }
    }

    /// 从包围盒构造轴对齐剖切盒
    pub fn from_aabb(aabb: Aabb) -> Self {
        Self::from_min_max(aabb.min, aabb.max)
    }

    /// 按中心点与半尺寸构造轴对齐剖切盒
    pub fn from_center_half_extents(center: Vec3, half_extents: Vec3) -> Self {
        let h = Vec3::new(half_extents.x.abs(), half_extents.y.abs(), half_extents.z.abs());
        Self::from_min_max(center - h, center + h)
    }

    /// 链式设置剖切盒的世界变换（旋转、平移、缩放）
    pub fn with_transform(mut self, transform: Transform3D) -> Self {
        self.transform = transform;
        self
    }

    /// 链式设置剖切盒六个剖面的盖色（只对闭合网格有意义）
    pub fn with_cap(mut self, color: Color) -> Self {
        self.cap = Some(color);
        self
    }
}

/// 归一化后的内部剖切平面（保留 `normal · p < distance` 的一侧）
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResolvedClipPlane {
    pub(crate) normal: Vec3,
    pub(crate) distance: f32,
    pub(crate) cap_linear: Option<[f32; 4]>,
}

impl ResolvedClipPlane {
    /// 展开用户剖切平面与可选剖切盒为统一的一组世界空间半空间（最多 [`MAX_GPU_CLIP_PLANES`] 个）
    pub(crate) fn resolve(planes: &[ClipPlane], clip_box: Option<ClipBox>) -> Vec<Self> {
        let mut out = Vec::with_capacity(planes.len().min(MAX_CLIP_PLANES) + if clip_box.is_some() { 6 } else { 0 });
        for p in planes.iter().take(MAX_CLIP_PLANES) {
            let len = p.normal.length();
            if !len.is_finite() || len <= 1e-6 || !p.distance.is_finite() {
                continue;
            }
            out.push(Self {
                normal: p.normal / len,
                distance: p.distance / len,
                cap_linear: p.cap.map(Color::to_linear),
            });
        }
        if let Some(b) = clip_box {
            let min = b.min.min(b.max);
            let max = b.min.max(b.max);
            let center = (min + max) * 0.5;
            let half = (max - min) * 0.5;
            if half.x > 1e-6 && half.y > 1e-6 && half.z > 1e-6 {
                let m = b.transform.to_mat4() * Mat4::from_translation(center) * Mat4::from_scale(half);
                if let Some(inv) = m.inverse() {
                    let cap_linear = b.cap.map(Color::to_linear);
                    for axis in 0..3 {
                        let row = Vec3::new(inv.cols[0][axis], inv.cols[1][axis], inv.cols[2][axis]);
                        let w = inv.cols[3][axis];
                        let len = row.length();
                        if !len.is_finite() || len <= 1e-6 {
                            continue;
                        }
                        let inv_len = 1.0 / len;
                        // 上边界：row · p + w <= 1
                        out.push(Self { normal: row * inv_len, distance: (1.0 - w) * inv_len, cap_linear });
                        // 下边界：row · p + w >= -1  <=>  -row · p <= 1 + w
                        out.push(Self { normal: -row * inv_len, distance: (1.0 + w) * inv_len, cap_linear });
                    }
                }
            }
        }
        out
    }

    /// 判断世界坐标点是否落在任一剖切平面的被剖掉一侧
    #[inline]
    pub(crate) fn is_clipped(planes: &[Self], p: Vec3) -> bool {
        planes.iter().any(|pl| pl.normal.dot(p) > pl.distance)
    }
}

/// 被其他物体挡住的选中/悬停轮廓部分怎么画
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OccludedOutline {
    /// 照常按不透明轮廓画出来
    Draw,
    /// 变淡画出来（默认，既有透视提示又不抢前景）
    #[default]
    Faded,
    /// 不画被挡住的部分
    Hidden,
}

/// 选中和悬停轮廓的外观设置
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionStyle {
    /// 选中物体的轮廓色
    pub color: Color,
    /// 鼠标悬停物体的轮廓色
    pub hover_color: Color,
    /// 轮廓线宽（屏幕逻辑像素，默认 `2.0`）
    pub width: f32,
    /// 被其他物体挡住的部分怎么画（默认 [`OccludedOutline::Faded`]）
    pub occluded: OccludedOutline,
}

impl Default for SelectionStyle {
    fn default() -> Self {
        Self {
            color: Color::hex(0xf59e0b),
            hover_color: Color::hex(0x60a5fa),
            width: 2.0,
            occluded: OccludedOutline::Faded,
        }
    }
}

impl SelectionStyle {
    /// 构造默认轮廓样式
    pub fn new() -> Self {
        Self::default()
    }

    /// 链式设置选中轮廓色
    pub fn with_color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// 链式设置悬停轮廓色
    pub fn with_hover_color(mut self, color: Color) -> Self {
        self.hover_color = color;
        self
    }

    /// 链式设置轮廓线宽（屏幕逻辑像素）
    pub fn with_width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// 链式设置被挡住部分的绘制方式
    pub fn with_occluded(mut self, occluded: OccludedOutline) -> Self {
        self.occluded = occluded;
        self
    }
}

/// 场景节点（可挂网格+材质，也可作为纯空分组节点承载子节点层级变换）
#[derive(Clone, Debug)]
pub struct Node3D {
    /// 节点可读名称（便于场景树/检查器展示）
    pub name: String,
    /// 可选父节点
    pub parent: Option<NodeId>,
    /// 相对父节点的局部变换
    pub transform: Transform3D,
    /// 可选几何网格（LOD 0 主网格）
    pub mesh: Option<MeshId>,
    /// 可选多级距离细节层次（按 `min_distance` 升序排列）
    pub lods: Vec<LodLevel>,
    /// 可选物理材质（为空时使用场景默认材质）
    pub mat: Option<MaterialId>,
    /// 是否可见
    pub visible: bool,
    /// 是否投射阴影
    pub cast_shadows: bool,
    /// 是否参与主视锥自动剔除（默认 `true`）
    pub frustum_cull: bool,
    /// 是否参与球体/胶囊体 BVH 防穿墙碰撞检测（默认 `true`；透明装饰、天空罩或粒子代理可设为 `false`）
    pub collidable: bool,
    /// 是否受场景剖切平面与剖切盒影响（默认 `true`；参考网格、标注辅助物体可设为 `false`）
    pub clippable: bool,
    /// 可选 GPU 实例化列表（非空时一次绘制调用画出全部实例）。共享的：每帧交给渲染时不复制
    pub instances: Arc<[InstanceData]>,
    /// 可选骨骼蒙皮绑定（关联骨骼树后由 GPU 顶点着色器全速实时蒙皮并同步投射阴影）
    pub skin: Option<SkinId>,
    /// 可选 Morph Targets 变形目标混合权重数组
    pub morph_weights: Vec<f32>,
    /// 线节点画的线段集和样式（[`Scene3D::add_line_node`]）
    pub lines: Option<(LinesId, LineStyle)>,
    /// 点节点画的点集和样式（[`Scene3D::add_point_node`]）
    pub points: Option<(PointsId, PointStyle)>,
    /// 大坐标锚点（双精度世界坐标，只对根节点有用）：节点的平移由它减去场景原点得出，挪原点时按它精确重算
    pub anchor: Option<DVec3>,
}

/// 独立实例批次对象（在场景中作为单个对象管理大量同网格同材质实例）
#[derive(Clone, Debug)]
pub struct InstanceBatch3D {
    /// 可读名称
    pub name: String,
    /// 主几何网格（LOD 0）
    pub mesh: MeshId,
    /// 可选多级距离细节层次（按 `min_distance` 升序排列）
    pub lods: Vec<LodLevel>,
    /// 物理材质编号
    pub mat: MaterialId,
    /// 是否可见
    pub visible: bool,
    /// 是否投射阴影
    pub cast_shadows: bool,
    /// 是否参与视锥与遮挡剔除（默认 `true`）
    pub frustum_cull: bool,
    /// 是否参与球体/胶囊体碰撞（默认 `true`）
    pub collidable: bool,
    /// 是否受场景剖切平面与剖切盒影响（默认 `true`）
    pub clippable: bool,
    /// 全部实例的世界空间变换列表（共享只读分页快照）
    pub transforms: super::InstanceTransforms,
}

/// 射线拾取命中结果
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct PickHit {
    /// 命中的节点编号（若命中独立实例批次 [`InstancesId`]，此字段为 `NodeId(0)`，请看 [`Self::instances`]）
    pub node: NodeId,
    /// 若命中独立实例批次（[`Scene3D::add_instances`]），为对应批次编号；普通节点为 `None`
    pub instances: Option<InstancesId>,
    /// 若命中实例化节点或独立实例批次，为命中实例下标
    pub instance: Option<usize>,
    /// 射线起点到命中点的距离
    pub distance: f32,
    /// 世界空间命中点
    pub point: Vec3,
    /// 世界空间命中面法线
    pub normal: Vec3,
    /// 命中点处的重心插值表面纹理 UV 坐标（可用于 3D 表面 2D UI 交互穿透、3D 绘制与贴花）
    pub uv: Vec2,
    /// 命中的三角形序号
    pub triangle: u32,
}
