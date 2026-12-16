//! 零依赖 3D 数学、变换、包围体、视锥体与射线求交工具集（右手坐标系：+X 右、+Y 上、+Z 朝向观察者；矩阵列主序对齐 WGSL）。

use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

/// 二维浮点向量
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    /// X 分量
    pub x: f32,
    /// Y 分量
    pub y: f32,
}

impl Vec2 {
    /// 零向量
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// 按分量构造
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// 转为数组
    pub const fn to_array(self) -> [f32; 2] {
        [self.x, self.y]
    }

    /// 长度
    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

impl From<[f32; 2]> for Vec2 {
    fn from(v: [f32; 2]) -> Self {
        Self::new(v[0], v[1])
    }
}

impl Add for Vec2 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl Sub for Vec2 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl Mul<f32> for Vec2 {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}

/// 双精度三维向量：大坐标（大地坐标、厂区坐标）用它表示，再换成场景原点附近的单精度坐标（见 [`crate::Scene3D::set_origin`]）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DVec3 {
    /// X 分量
    pub x: f64,
    /// Y 分量
    pub y: f64,
    /// Z 分量
    pub z: f64,
}

impl DVec3 {
    /// 零向量
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };

    /// 按分量构造
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// 长度
    pub fn length(self) -> f64 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    /// 换成单精度（只对原点附近的小坐标用）
    pub fn as_vec3(self) -> Vec3 {
        Vec3::new(self.x as f32, self.y as f32, self.z as f32)
    }
}

impl From<Vec3> for DVec3 {
    fn from(v: Vec3) -> Self {
        Self::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
    }
}

impl Add for DVec3 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl Sub for DVec3 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Mul<f64> for DVec3 {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

/// 三维浮点向量
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    /// X 分量
    pub x: f32,
    /// Y 分量
    pub y: f32,
    /// Z 分量
    pub z: f32,
}

impl Vec3 {
    /// 零向量 `(0, 0, 0)`
    pub const ZERO: Self = Self::splat(0.0);
    /// 全一向量 `(1, 1, 1)`
    pub const ONE: Self = Self::splat(1.0);
    /// 单位 X 轴 `(1, 0, 0)`
    pub const X: Self = Self::new(1.0, 0.0, 0.0);
    /// 单位 Y 轴 `(0, 1, 0)`
    pub const Y: Self = Self::new(0.0, 1.0, 0.0);
    /// 单位 Z 轴 `(0, 0, 1)`
    pub const Z: Self = Self::new(0.0, 0.0, 1.0);

    /// 按分量构造
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    /// 三个分量取相同值
    pub const fn splat(v: f32) -> Self {
        Self { x: v, y: v, z: v }
    }

    /// 转为数组
    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    /// 扩展为四维向量
    pub const fn extend(self, w: f32) -> Vec4 {
        Vec4::new(self.x, self.y, self.z, w)
    }

    /// 点积
    #[inline]
    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    /// 叉积（右手定则）
    #[inline]
    pub fn cross(self, rhs: Self) -> Self {
        Self::new(self.y * rhs.z - self.z * rhs.y, self.z * rhs.x - self.x * rhs.z, self.x * rhs.y - self.y * rhs.x)
    }

    /// 长度平方
    #[inline]
    pub fn length_squared(self) -> f32 {
        self.dot(self)
    }

    /// 欧氏长度
    #[inline]
    pub fn length(self) -> f32 {
        self.length_squared().sqrt()
    }

    /// 归一化；零向量返回零向量
    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        let len = self.length();
        if len > 1e-8 { self / len } else { Self::ZERO }
    }

    /// 逐分量取最小值
    #[inline]
    pub fn min(self, rhs: Self) -> Self {
        Self::new(self.x.min(rhs.x), self.y.min(rhs.y), self.z.min(rhs.z))
    }

    /// 逐分量取最大值
    #[inline]
    pub fn max(self, rhs: Self) -> Self {
        Self::new(self.x.max(rhs.x), self.y.max(rhs.y), self.z.max(rhs.z))
    }

    /// 线性插值
    #[inline]
    pub fn lerp(self, rhs: Self, t: f32) -> Self {
        self + (rhs - self) * t
    }

    /// 两点间距离
    #[inline]
    pub fn distance(self, rhs: Self) -> f32 {
        (self - rhs).length()
    }
}

impl From<[f32; 3]> for Vec3 {
    fn from([x, y, z]: [f32; 3]) -> Self {
        Self::new(x, y, z)
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, r: Self) -> Self {
        Self::new(self.x + r.x, self.y + r.y, self.z + r.z)
    }
}
impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, r: Self) {
        *self = *self + r;
    }
}
impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, r: Self) -> Self {
        Self::new(self.x - r.x, self.y - r.y, self.z - r.z)
    }
}
impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, r: Self) {
        *self = *self - r;
    }
}
impl Mul<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}
impl Mul<Vec3> for f32 {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        v * self
    }
}
impl Mul<Vec3> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, r: Self) -> Self {
        Self::new(self.x * r.x, self.y * r.y, self.z * r.z)
    }
}
impl Div<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, s: f32) -> Self {
        Self::new(self.x / s, self.y / s, self.z / s)
    }
}
impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

/// 四维浮点向量
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec4 {
    /// X 分量
    pub x: f32,
    /// Y 分量
    pub y: f32,
    /// Z 分量
    pub z: f32,
    /// W 分量
    pub w: f32,
}

impl Vec4 {
    /// 零向量
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 0.0 };

    /// 按分量构造
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    /// 取前三分量
    pub const fn xyz(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// 转为数组
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.z, self.w]
    }

    /// 四维点积
    #[inline]
    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z + self.w * rhs.w
    }
}

/// 单位四元数（表示三维旋转）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    /// 虚部 X
    pub x: f32,
    /// 虚部 Y
    pub y: f32,
    /// 虚部 Z
    pub z: f32,
    /// 实部 W
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    /// 恒等旋转
    pub const IDENTITY: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

    /// 按分量构造
    pub const fn from_xyzw(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    /// 绕任意轴旋转 `angle` 弧度
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Self {
        let a = axis.normalize_or_zero();
        let (s, c) = (angle * 0.5).sin_cos();
        Self { x: a.x * s, y: a.y * s, z: a.z * s, w: c }
    }

    /// 按 Y-X-Z 欧拉角（偏航 `yaw`、俯仰 `pitch`、滚转 `roll`，单位弧度）构造旋转
    pub fn from_euler_yxz(yaw: f32, pitch: f32, roll: f32) -> Self {
        Self::from_axis_angle(Vec3::Y, yaw) * Self::from_axis_angle(Vec3::X, pitch) * Self::from_axis_angle(Vec3::Z, roll)
    }

    /// 归一化
    pub fn normalize(self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if len > 1e-8 {
            Self { x: self.x / len, y: self.y / len, z: self.z / len, w: self.w / len }
        } else {
            Self::IDENTITY
        }
    }

    /// 共轭（单位四元数即逆旋转）
    pub const fn conjugate(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z, w: self.w }
    }

    /// 旋转三维向量
    pub fn rotate_vec3(self, v: Vec3) -> Vec3 {
        let u = Vec3::new(self.x, self.y, self.z);
        let t = u.cross(v) * 2.0;
        v + t * self.w + u.cross(t)
    }

    /// 球面线性插值（最短路径）
    pub fn slerp(self, mut rhs: Self, t: f32) -> Self {
        let mut dot = self.x * rhs.x + self.y * rhs.y + self.z * rhs.z + self.w * rhs.w;
        if dot < 0.0 {
            dot = -dot;
            rhs = Self { x: -rhs.x, y: -rhs.y, z: -rhs.z, w: -rhs.w };
        }
        if dot > 0.9995 {
            return Self {
                x: self.x + (rhs.x - self.x) * t,
                y: self.y + (rhs.y - self.y) * t,
                z: self.z + (rhs.z - self.z) * t,
                w: self.w + (rhs.w - self.w) * t,
            }
            .normalize();
        }
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin_t = theta.sin();
        let a = ((1.0 - t) * theta).sin() / sin_t;
        let b = (t * theta).sin() / sin_t;
        Self {
            x: self.x * a + rhs.x * b,
            y: self.y * a + rhs.y * b,
            z: self.z * a + rhs.z * b,
            w: self.w * a + rhs.w * b,
        }
    }
}

impl Mul for Quat {
    type Output = Self;
    fn mul(self, r: Self) -> Self {
        Self {
            x: self.w * r.x + self.x * r.w + self.y * r.z - self.z * r.y,
            y: self.w * r.y - self.x * r.z + self.y * r.w + self.z * r.x,
            z: self.w * r.z + self.x * r.y - self.y * r.x + self.z * r.w,
            w: self.w * r.w - self.x * r.x - self.y * r.y - self.z * r.z,
        }
    }
}

/// 4×4 列主序矩阵（直接匹配 WGSL `mat4x4<f32>` 内存布局）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4 {
    /// 四个列向量
    pub cols: [[f32; 4]; 4],
}

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    /// 单位矩阵
    pub const IDENTITY: Self = Self {
        cols: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    /// 按四列构造
    pub const fn from_cols(cols: [[f32; 4]; 4]) -> Self {
        Self { cols }
    }

    /// 导出原始列主序浮点数组
    pub const fn to_cols_array_2d(self) -> [[f32; 4]; 4] {
        self.cols
    }

    /// 平移矩阵
    pub const fn from_translation(t: Vec3) -> Self {
        Self {
            cols: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [t.x, t.y, t.z, 1.0],
            ],
        }
    }

    /// 缩放矩阵
    pub const fn from_scale(s: Vec3) -> Self {
        Self {
            cols: [
                [s.x, 0.0, 0.0, 0.0],
                [0.0, s.y, 0.0, 0.0],
                [0.0, 0.0, s.z, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// 由平移、旋转（四元数）与缩放组合变换矩阵（`T * R * S`）
    pub fn from_scale_rotation_translation(scale: Vec3, rotation: Quat, translation: Vec3) -> Self {
        let q = rotation.normalize();
        let (x2, y2, z2) = (q.x + q.x, q.y + q.y, q.z + q.z);
        let (xx, xy, xz) = (q.x * x2, q.x * y2, q.x * z2);
        let (yy, yz, zz) = (q.y * y2, q.y * z2, q.z * z2);
        let (wx, wy, wz) = (q.w * x2, q.w * y2, q.w * z2);

        Self {
            cols: [
                [(1.0 - (yy + zz)) * scale.x, (xy + wz) * scale.x, (xz - wy) * scale.x, 0.0],
                [(xy - wz) * scale.y, (1.0 - (xx + zz)) * scale.y, (yz + wx) * scale.y, 0.0],
                [(xz + wy) * scale.z, (yz - wx) * scale.z, (1.0 - (xx + yy)) * scale.z, 0.0],
                [translation.x, translation.y, translation.z, 1.0],
            ],
        }
    }

    /// 右手观察矩阵（`eye` 看向 `target`，`up` 为上方向）
    pub fn look_at_rh(eye: Vec3, target: Vec3, up: Vec3) -> Self {
        let f = (target - eye).normalize_or_zero();
        let s = f.cross(up).normalize_or_zero();
        let u = s.cross(f);
        Self {
            cols: [
                [s.x, u.x, -f.x, 0.0],
                [s.y, u.y, -f.y, 0.0],
                [s.z, u.z, -f.z, 0.0],
                [-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0],
            ],
        }
    }

    /// 右手 **Reversed-Z 无限远透视投影矩阵**（近平面映射到深度 `1.0`，无限远映射到 `0.0`，彻底消除远景深度闪烁）
    pub fn perspective_infinite_reverse_rh(fov_y_rad: f32, aspect: f32, near: f32) -> Self {
        let f = 1.0 / (fov_y_rad * 0.5).tan().max(1e-6);
        let aspect = aspect.max(1e-4);
        Self {
            cols: [
                [f / aspect, 0.0, 0.0, 0.0],
                [0.0, f, 0.0, 0.0],
                [0.0, 0.0, 0.0, -1.0],
                [0.0, 0.0, near, 0.0],
            ],
        }
    }

    /// 右手 **Reversed-Z 正交投影矩阵**（`near → 1.0`，`far → 0.0`）
    pub fn orthographic_reverse_rh(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Self {
        let rml = (right - left).max(1e-6);
        let tmb = (top - bottom).max(1e-6);
        let fmn = (far - near).max(1e-6);
        Self {
            cols: [
                [2.0 / rml, 0.0, 0.0, 0.0],
                [0.0, 2.0 / tmb, 0.0, 0.0],
                [0.0, 0.0, 1.0 / fmn, 0.0],
                [-(right + left) / rml, -(top + bottom) / tmb, far / fmn, 1.0],
            ],
        }
    }

    /// 右手标准深度 `[0, 1]` 透视投影矩阵（供聚光灯与全向点光源阴影贴图使用：`near → 0.0`，`far → 1.0`）
    pub fn perspective_rh(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> Self {
        let f = 1.0 / (fov_y_rad * 0.5).tan().max(1e-6);
        let aspect = aspect.max(1e-4);
        let near = near.max(1e-4);
        let far = far.max(near + 1e-3);
        let fmn = far - near;
        Self {
            cols: [
                [f / aspect, 0.0, 0.0, 0.0],
                [0.0, f, 0.0, 0.0],
                [0.0, 0.0, -far / fmn, -1.0],
                [0.0, 0.0, -(far * near) / fmn, 0.0],
            ],
        }
    }

    /// 右手标准深度 `[0, 1]` 正交投影矩阵（供级联阴影贴图使用：`near → 0.0`，`far → 1.0`）
    pub fn orthographic_rh(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Self {
        let rml = (right - left).max(1e-6);
        let tmb = (top - bottom).max(1e-6);
        let fmn = (far - near).max(1e-6);
        Self {
            cols: [
                [2.0 / rml, 0.0, 0.0, 0.0],
                [0.0, 2.0 / tmb, 0.0, 0.0],
                [0.0, 0.0, -1.0 / fmn, 0.0],
                [-(right + left) / rml, -(top + bottom) / tmb, -near / fmn, 1.0],
            ],
        }
    }

    /// 矩阵乘法
    #[inline]
    pub fn mul_mat4(self, rhs: Self) -> Self {
        let mut out = [[0.0_f32; 4]; 4];
        for (c, col) in out.iter_mut().enumerate() {
            for (r, cell) in col.iter_mut().enumerate() {
                *cell = self.cols[0][r] * rhs.cols[c][0]
                    + self.cols[1][r] * rhs.cols[c][1]
                    + self.cols[2][r] * rhs.cols[c][2]
                    + self.cols[3][r] * rhs.cols[c][3];
            }
        }
        Self { cols: out }
    }

    /// 变换四维向量
    #[inline]
    pub fn mul_vec4(self, v: Vec4) -> Vec4 {
        Vec4::new(
            self.cols[0][0] * v.x + self.cols[1][0] * v.y + self.cols[2][0] * v.z + self.cols[3][0] * v.w,
            self.cols[0][1] * v.x + self.cols[1][1] * v.y + self.cols[2][1] * v.z + self.cols[3][1] * v.w,
            self.cols[0][2] * v.x + self.cols[1][2] * v.y + self.cols[2][2] * v.z + self.cols[3][2] * v.w,
            self.cols[0][3] * v.x + self.cols[1][3] * v.y + self.cols[2][3] * v.z + self.cols[3][3] * v.w,
        )
    }

    /// 变换三维点（自动透视除法）
    #[inline]
    pub fn project_point3(self, p: Vec3) -> Vec3 {
        let v = self.mul_vec4(p.extend(1.0));
        if v.w.abs() > 1e-8 { v.xyz() / v.w } else { v.xyz() }
    }

    /// 变换仿射三维点（假设 `w = 1`）
    #[inline]
    pub fn transform_point3(self, p: Vec3) -> Vec3 {
        self.mul_vec4(p.extend(1.0)).xyz()
    }

    /// 变换三维方向向量（忽略平移）
    #[inline]
    pub fn transform_vector3(self, v: Vec3) -> Vec3 {
        self.mul_vec4(v.extend(0.0)).xyz()
    }

    /// 转置矩阵
    pub fn transpose(self) -> Self {
        let mut out = [[0.0_f32; 4]; 4];
        for (c, col) in out.iter_mut().enumerate() {
            for (r, cell) in col.iter_mut().enumerate() {
                *cell = self.cols[r][c];
            }
        }
        Self { cols: out }
    }

    /// 通用 4×4 矩阵求逆（伴随矩阵法）；奇异矩阵返回 `None`
    pub fn inverse(self) -> Option<Self> {
        let m = self.cols;
        let a2323 = m[2][2] * m[3][3] - m[3][2] * m[2][3];
        let a1323 = m[1][2] * m[3][3] - m[3][2] * m[1][3];
        let a1223 = m[1][2] * m[2][3] - m[2][2] * m[1][3];
        let a0323 = m[0][2] * m[3][3] - m[3][2] * m[0][3];
        let a0223 = m[0][2] * m[2][3] - m[2][2] * m[0][3];
        let a0123 = m[0][2] * m[1][3] - m[1][2] * m[0][3];
        let a2313 = m[2][1] * m[3][3] - m[3][1] * m[2][3];
        let a1313 = m[1][1] * m[3][3] - m[3][1] * m[1][3];
        let a1213 = m[1][1] * m[2][3] - m[2][1] * m[1][3];
        let a2312 = m[2][1] * m[3][2] - m[3][1] * m[2][2];
        let a1312 = m[1][1] * m[3][2] - m[3][1] * m[1][2];
        let a1212 = m[1][1] * m[2][2] - m[2][1] * m[1][2];
        let a0313 = m[0][1] * m[3][3] - m[3][1] * m[0][3];
        let a0213 = m[0][1] * m[2][3] - m[2][1] * m[0][3];
        let a0312 = m[0][1] * m[3][2] - m[3][1] * m[0][2];
        let a0212 = m[0][1] * m[2][2] - m[2][1] * m[0][2];
        let a0113 = m[0][1] * m[1][3] - m[1][1] * m[0][3];
        let a0112 = m[0][1] * m[1][2] - m[1][1] * m[0][2];

        let det = m[0][0] * (m[1][1] * a2323 - m[2][1] * a1323 + m[3][1] * a1223)
            - m[1][0] * (m[0][1] * a2323 - m[2][1] * a0323 + m[3][1] * a0223)
            + m[2][0] * (m[0][1] * a1323 - m[1][1] * a0323 + m[3][1] * a0123)
            - m[3][0] * (m[0][1] * a1223 - m[1][1] * a0223 + m[2][1] * a0123);
        // 判断奇异看相对大小，不看绝对值：行列式最大不超过各列长度之积（阿达马不等式），比值太小才算奇异。
        // 以前用绝对阈值 1e-12，缩放 0.00005 的物体（以米为单位的模型里画几十微米的零件）会被当成不可逆
        let bound = m.iter().map(|c| (c[0] * c[0] + c[1] * c[1] + c[2] * c[2] + c[3] * c[3]).sqrt()).product::<f32>();
        if !det.is_finite() || det == 0.0 || det.abs() <= bound * 1e-9 {
            return None;
        }
        let inv = 1.0 / det;
        Some(Self {
            cols: [
                [
                    inv * (m[1][1] * a2323 - m[2][1] * a1323 + m[3][1] * a1223),
                    inv * -(m[0][1] * a2323 - m[2][1] * a0323 + m[3][1] * a0223),
                    inv * (m[0][1] * a1323 - m[1][1] * a0323 + m[3][1] * a0123),
                    inv * -(m[0][1] * a1223 - m[1][1] * a0223 + m[2][1] * a0123),
                ],
                [
                    inv * -(m[1][0] * a2323 - m[2][0] * a1323 + m[3][0] * a1223),
                    inv * (m[0][0] * a2323 - m[2][0] * a0323 + m[3][0] * a0223),
                    inv * -(m[0][0] * a1323 - m[1][0] * a0323 + m[3][0] * a0123),
                    inv * (m[0][0] * a1223 - m[1][0] * a0223 + m[2][0] * a0123),
                ],
                [
                    inv * (m[1][0] * a2313 - m[2][0] * a1313 + m[3][0] * a1213),
                    inv * -(m[0][0] * a2313 - m[2][0] * a0313 + m[3][0] * a0213),
                    inv * (m[0][0] * a1313 - m[1][0] * a0313 + m[3][0] * a0113),
                    inv * -(m[0][0] * a1213 - m[1][0] * a0213 + m[2][0] * a0113),
                ],
                [
                    inv * -(m[1][0] * a2312 - m[2][0] * a1312 + m[3][0] * a1212),
                    inv * (m[0][0] * a2312 - m[2][0] * a0312 + m[3][0] * a0212),
                    inv * -(m[0][0] * a1312 - m[1][0] * a0312 + m[3][0] * a0112),
                    inv * (m[0][0] * a1212 - m[1][0] * a0212 + m[2][0] * a0112),
                ],
            ],
        })
    }

    /// 供非等比缩放法线变换使用的逆转置左上 3×3（按 4×4 对齐存储便于上传 WGSL）
    pub fn normal_matrix_mat4(self) -> Self {
        let mut upper = self;
        upper.cols[3] = [0.0, 0.0, 0.0, 1.0];
        upper.cols[0][3] = 0.0;
        upper.cols[1][3] = 0.0;
        upper.cols[2][3] = 0.0;
        upper.inverse().map_or(Self::IDENTITY, Self::transpose)
    }

    /// 取三个轴向的绝对最大缩放系数（用于包围球变换）
    pub fn max_scale(self) -> f32 {
        let sx = Vec3::new(self.cols[0][0], self.cols[0][1], self.cols[0][2]).length();
        let sy = Vec3::new(self.cols[1][0], self.cols[1][1], self.cols[1][2]).length();
        let sz = Vec3::new(self.cols[2][0], self.cols[2][1], self.cols[2][2]).length();
        sx.max(sy).max(sz)
    }

    /// 写入小端字节流（64 字节）
    pub fn write_bytes(self, out: &mut Vec<u8>) {
        for col in self.cols {
            for f in col {
                out.extend_from_slice(&f.to_ne_bytes());
            }
        }
    }
}

impl Mul for Mat4 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.mul_mat4(rhs)
    }
}

/// 三维节点局部变换（平移、四元数旋转、非均匀缩放）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform3D {
    /// 位置
    pub translation: Vec3,
    /// 旋转
    pub rotation: Quat,
    /// 缩放
    pub scale: Vec3,
}

impl Default for Transform3D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform3D {
    /// 单位变换
    pub const IDENTITY: Self = Self { translation: Vec3::ZERO, rotation: Quat::IDENTITY, scale: Vec3::ONE };

    /// 仅平移
    pub fn from_xyz(x: f32, y: f32, z: f32) -> Self {
        Self { translation: Vec3::new(x, y, z), ..Self::IDENTITY }
    }

    /// 仅平移（接受 [`Vec3`]）
    pub fn from_translation(translation: Vec3) -> Self {
        Self { translation, ..Self::IDENTITY }
    }

    /// 链式设置位置
    pub fn with_translation(mut self, translation: Vec3) -> Self {
        self.translation = translation;
        self
    }

    /// 链式设置旋转（四元数）
    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    /// 链式设置 Y-X-Z 欧拉角旋转（弧度）
    pub fn with_euler_yxz(mut self, yaw: f32, pitch: f32, roll: f32) -> Self {
        self.rotation = Quat::from_euler_yxz(yaw, pitch, roll);
        self
    }

    /// 链式设置等比缩放
    pub fn with_uniform_scale(mut self, s: f32) -> Self {
        self.scale = Vec3::splat(s);
        self
    }

    /// 链式设置各轴缩放
    pub fn with_scale(mut self, scale: Vec3) -> Self {
        self.scale = scale;
        self
    }

    /// 转为 4×4 模型矩阵
    pub fn to_mat4(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

/// 轴对齐包围盒（AABB）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// 最小角点
    pub min: Vec3,
    /// 最大角点
    pub max: Vec3,
}

impl Aabb {
    /// 空包围盒（供累加点集）
    pub const EMPTY: Self = Self { min: Vec3::splat(f32::INFINITY), max: Vec3::splat(f32::NEG_INFINITY) };

    /// 由最小/最大点构造
    pub const fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    /// 扩展以包含点 `p`
    pub fn include(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    /// 两个包围盒有没有重叠（贴着边也算）
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }

    /// 合并另一个包围盒
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self { min: self.min.min(other.min), max: self.max.max(other.max) }
    }

    /// 是否为空
    pub fn is_empty(self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z
    }

    /// 中心点
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// 半尺寸
    pub fn half_extents(self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    /// 转为外接包围球
    pub fn bounding_sphere(self) -> BoundingSphere {
        if self.is_empty() {
            return BoundingSphere { center: Vec3::ZERO, radius: 0.0 };
        }
        BoundingSphere { center: self.center(), radius: self.half_extents().length() }
    }

    /// 经仿射矩阵变换后的世界轴对齐包围盒
    pub fn transform(self, m: Mat4) -> Self {
        if self.is_empty() {
            return self;
        }
        // 每个输出轴都是三个独立区间的线性和。保持与 transform_point3 相同的运算顺序，
        // 在负缩放、剪切和大坐标下无需中心与半径之间的往返舍入。
        let axis = |i: usize| Vec3::new(m.cols[i][0], m.cols[i][1], m.cols[i][2]);
        let (x, y, z, t) = (axis(0), axis(1), axis(2), axis(3));
        let (x0, x1) = (x * self.min.x, x * self.max.x);
        let (y0, y1) = (y * self.min.y, y * self.max.y);
        let (z0, z1) = (z * self.min.z, z * self.max.z);
        Self {
            min: x0.min(x1) + y0.min(y1) + z0.min(z1) + t,
            max: x0.max(x1) + y0.max(y1) + z0.max(z1) + t,
        }
    }
}

/// 包围球（用于快速视锥剔除）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundingSphere {
    /// 球心
    pub center: Vec3,
    /// 半径
    pub radius: f32,
}

impl BoundingSphere {
    /// 经模型矩阵变换到世界空间
    pub fn transform(self, m: Mat4) -> Self {
        Self { center: m.transform_point3(self.center), radius: self.radius * m.max_scale() }
    }
}

/// 视锥体（由 5 或 6 个归一化朝内平面构成，用于快速包围球与紧密 AABB 视锥剔除）
#[derive(Clone, Copy, Debug)]
pub struct Frustum {
    planes: [Vec4; 6],
    plane_count: usize,
}

impl Frustum {
    /// 从 Reversed-Z（`z ∈ [0, 1]`，近平面 `z = 1`）的 `view_proj` 矩阵提取左、右、下、上、近五个裁剪平面
    pub fn from_view_proj_reverse_z(vp: Mat4) -> Self {
        let (r0, r1, r2, r3) = Self::rows(vp);
        Self {
            planes: [
                Self::normalize_plane(Self::add4(r3, r0)), // Left: x + w >= 0
                Self::normalize_plane(Self::sub4(r3, r0)), // Right: w - x >= 0
                Self::normalize_plane(Self::add4(r3, r1)), // Bottom: y + w >= 0
                Self::normalize_plane(Self::sub4(r3, r1)), // Top: w - y >= 0
                Self::normalize_plane(Self::sub4(r3, r2)), // Near (Reversed-Z): w - z >= 0
                Vec4::ZERO,
            ],
            plane_count: 5,
        }
    }

    /// 从标准深度 `[0, 1]`（`near → 0`，`far → 1`）的 `view_proj` 矩阵提取全部六个裁剪平面（适合局部光阴影视锥剔除）
    pub fn from_view_proj_standard_z(vp: Mat4) -> Self {
        let (r0, r1, r2, r3) = Self::rows(vp);
        Self {
            planes: [
                Self::normalize_plane(Self::add4(r3, r0)), // Left: x + w >= 0
                Self::normalize_plane(Self::sub4(r3, r0)), // Right: w - x >= 0
                Self::normalize_plane(Self::add4(r3, r1)), // Bottom: y + w >= 0
                Self::normalize_plane(Self::sub4(r3, r1)), // Top: w - y >= 0
                Self::normalize_plane(r2),                 // Near (Standard-Z): z >= 0
                Self::normalize_plane(Self::sub4(r3, r2)), // Far (Standard-Z): w - z >= 0
            ],
            plane_count: 6,
        }
    }

    #[inline]
    fn rows(vp: Mat4) -> (Vec4, Vec4, Vec4, Vec4) {
        let row = |r: usize| Vec4::new(vp.cols[0][r], vp.cols[1][r], vp.cols[2][r], vp.cols[3][r]);
        (row(0), row(1), row(2), row(3))
    }

    #[inline]
    fn normalize_plane(p: Vec4) -> Vec4 {
        let len = p.xyz().length();
        if len > 1e-8 { Vec4::new(p.x / len, p.y / len, p.z / len, p.w / len) } else { p }
    }

    #[inline]
    fn add4(a: Vec4, b: Vec4) -> Vec4 {
        Vec4::new(a.x + b.x, a.y + b.y, a.z + b.z, a.w + b.w)
    }

    #[inline]
    fn sub4(a: Vec4, b: Vec4) -> Vec4 {
        Vec4::new(a.x - b.x, a.y - b.y, a.z - b.z, a.w - b.w)
    }

    /// 获取内部裁剪平面数组与有效平面个数（供 GPU 计算着色器打包上传）
    #[inline]
    pub(crate) fn raw_planes(&self) -> ([Vec4; 6], usize) {
        (self.planes, self.plane_count)
    }

    /// 判断包围球是否与视锥体相交或位于其内部
    pub fn intersects_sphere(&self, s: BoundingSphere) -> bool {
        for i in 0..self.plane_count {
            let p = self.planes[i];
            let dist = p.x * s.center.x + p.y * s.center.y + p.z * s.center.z + p.w;
            if dist < -s.radius {
                return false;
            }
        }
        true
    }

    /// 保守判断整个包围盒都在视锥内。边界不确定时仍逐实例检查。
    pub(crate) fn contains_aabb(&self, bounds: Aabb) -> bool {
        !bounds.is_empty() && self.planes[..self.plane_count].iter().all(|p| {
            let x = p.x * if p.x >= 0.0 { bounds.min.x } else { bounds.max.x };
            let y = p.y * if p.y >= 0.0 { bounds.min.y } else { bounds.max.y };
            let z = p.z * if p.z >= 0.0 { bounds.min.z } else { bounds.max.z };
            let scale = x.abs() + y.abs() + z.abs() + p.w.abs();
            x + y + z + p.w > (1e-6 * scale).max(1e-5)
        })
    }

    /// 判断轴对齐包围盒（AABB）是否与视锥体相交或位于其内部（正顶点精确测试，比包围球更紧凑）
    pub fn intersects_aabb(&self, aabb: Aabb) -> bool {
        if aabb.is_empty() {
            return false;
        }
        for i in 0..self.plane_count {
            let p = self.planes[i];
            let px = if p.x >= 0.0 { aabb.max.x } else { aabb.min.x };
            let py = if p.y >= 0.0 { aabb.max.y } else { aabb.min.y };
            let pz = if p.z >= 0.0 { aabb.max.z } else { aabb.min.z };
            if p.x * px + p.y * py + p.z * pz + p.w < 0.0 {
                return false;
            }
        }
        true
    }
}

/// 三维射线（用于拾取与屏幕投影）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    /// 起点
    pub origin: Vec3,
    /// 单位方向
    pub direction: Vec3,
}

impl Ray {
    /// 构造射线（自动归一化方向）
    pub fn new(origin: Vec3, direction: Vec3) -> Self {
        Self { origin, direction: direction.normalize_or_zero() }
    }

    /// 射线上距离 `t` 处的世界坐标
    pub fn at(self, t: f32) -> Vec3 {
        self.origin + self.direction * t
    }

    /// 射线与轴对齐包围盒求交，命中返回最近正距离 `t`
    pub fn intersect_aabb(self, aabb: Aabb) -> Option<f32> {
        if aabb.is_empty() {
            return None;
        }
        let mut tmin = 0.0_f32;
        let mut tmax = f32::INFINITY;
        let o = self.origin.to_array();
        let d = self.direction.to_array();
        let bmin = aabb.min.to_array();
        let bmax = aabb.max.to_array();
        for i in 0..3 {
            if d[i].abs() < 1e-8 {
                if o[i] < bmin[i] || o[i] > bmax[i] {
                    return None;
                }
            } else {
                let inv = 1.0 / d[i];
                let mut t1 = (bmin[i] - o[i]) * inv;
                let mut t2 = (bmax[i] - o[i]) * inv;
                if t1 > t2 {
                    std::mem::swap(&mut t1, &mut t2);
                }
                tmin = tmin.max(t1);
                tmax = tmax.min(t2);
                if tmin > tmax {
                    return None;
                }
            }
        }
        Some(tmin)
    }

    /// 射线与三角形精确求交（Möller–Trumbore 算法），命中返回 `(t, u, v)`
    pub fn intersect_triangle(self, v0: Vec3, v1: Vec3, v2: Vec3) -> Option<(f32, f32, f32)> {
        let e1 = v1 - v0;
        let e2 = v2 - v0;
        let p = self.direction.cross(e2);
        let det = e1.dot(p);
        if det.abs() < 1e-8 {
            return None;
        }
        let inv_det = 1.0 / det;
        let tvec = self.origin - v0;
        let u = tvec.dot(p) * inv_det;
        if !(0.0..=1.0).contains(&u) {
            return None;
        }
        let q = tvec.cross(e1);
        let v = self.direction.dot(q) * inv_det;
        if v < 0.0 || u + v > 1.0 {
            return None;
        }
        let t = e2.dot(q) * inv_det;
        (t > 1e-6).then_some((t, u, v))
    }
}
