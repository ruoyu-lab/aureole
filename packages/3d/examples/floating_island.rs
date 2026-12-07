//! `aureole-3d` 官方综合参考示例 —— **四季体素浮空小岛（Floating Voxel Island）**。
//!
//! 采用全扁平 3D 体积数组（`VoxelVolume`）与微缩体素建模（约 75 万~85 万体素方块、边长 `0.056`，
//! 较前代 14.5 万方块提升 5×+ 密度），结合线性缓存连续的隐藏面剔除与 4 级逐顶点环境光遮蔽（Vertex AO），
//! 集中展示 `aureole-3d` 的核心渲染与交互能力：
//! - **八十万级体素实时烘焙**：无哈希紧凑 3D 字节体积数组 + 哨兵零分支邻居查表，四季切换重烘焙毫秒级完成；
//! - **精雕微缩建筑与多维地貌**：层理倒锥浮岩、双色发光天空晶簇与贴崖垂蔓、多层石砌梯田与踏步、山泉石窟与溪谷跌水、
//!   翡翠池塘（双层荷叶荷花与芦苇）、双券石拱木桥、半木斜撑桁架阿尔卑斯木屋（老虎窗、十字窗格花箱、烟囱与菜园石井）、
//!   八角收分风车塔（悬挑木廊、双层格子木帆与摇曳鎏金风向标）、**溪畔水车磨坊（旋转 12 斗大水车轮）**、
//!   **西南崖边八角观景凉亭（翘角攒尖顶与摆动暖金宫灯）**、临水木栈桥与随波摇曳小木船、八座雕花石灯笼、
//!   **四座浮空副岛（含悬浮自转晶核与反向符文石环的晶石圣坛）**以及**绕岛巡航的体素天空飞艇**；
//! - **物理水体与五重粒子生态**：真实水折射率（IOR `1.333`）池塘与双层悬崖飞瀑、双层水底锦鲤交错游动、
//!   瀑布水雾、水车飞溅水花、烟囱袅袅炊烟、晶石圣坛升腾星尘与四季氛围粒子（樱瓣 / HDR 流萤 / 红枫 / 飞雪）；
//! - **多层次生态动画交响**：风车帆翼、风向标摆动、水车旋转、天空飞艇波浪巡航与高速螺旋桨、4 座副岛错相呼吸摇曳、
//!   晶石圣坛能量核与符文环、小木船横纵摇曳、凉亭悬灯轻摆、双层流云、真实振翅领航白鸟与盘旋鸟群、双层游动锦鲤。
//!
//! ```bash
//! cd packages
//! cargo run --release -p aureole-3d --example floating_island
//! ```

use std::f32::consts::{PI, TAU};
use std::time::Duration;

use aureole::gpu::{GpuSurfaceHandle, SurfaceFormat};
use aureole::prelude::*;
use aureole::theme::tone;
use aureole_3d::prelude::*;
use aureole_kit::prelude::*;
use aureole_theme::Look;

/// 微缩体素边长（世界单位；较前代 `0.095` 线性加密约 `1.7×`，体积方块量级达 `~80 万`）
const VOXEL: f32 = 0.056;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Season {
    Spring,
    Summer,
    Autumn,
    Winter,
}

impl Season {
    fn from_idx(i: u8) -> Self {
        match i {
            0 => Self::Spring,
            1 => Self::Summer,
            2 => Self::Autumn,
            _ => Self::Winter,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Spring => "春樱",
            Self::Summer => "夏萤",
            Self::Autumn => "秋枫",
            Self::Winter => "冬雪",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimeOfDay {
    Day,
    Sunset,
    Night,
}

impl TimeOfDay {
    fn from_idx(i: u8) -> Self {
        match i {
            0 => Self::Day,
            1 => Self::Sunset,
            _ => Self::Night,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoxelKind {
    Grass = 1,
    LushGrass = 2,
    Dirt = 3,
    Stone = 4,
    DarkStone = 5,
    MossStone = 6,
    PathStone = 7,
    Riverbed = 8,
    Crystal = 9,
    Wood = 10,
    DarkWood = 11,
    Plank = 12,
    Roof = 13,
    RoofTrim = 14,
    Plaster = 15,
    LeafHero = 16,
    LeafHeroLight = 17,
    LeafAlt = 18,
    PineLeaf = 19,
    FlowerA = 20,
    FlowerB = 21,
    FlowerC = 22,
    Vine = 23,
    SnowCap = 24,
    Chimney = 25,
    Sail = 26,
    LilyPad = 27,
    Foam = 28,
    Reed = 29,
    Mushroom = 30,
    CopperRoof = 31,
    GoldTrim = 32,
    Brick = 33,
    SlateRoof = 34,
    WetWood = 35,
    FabricRed = 36,
    FabricCream = 37,
    LanternPaper = 38,
    CropGold = 39,
    Pumpkin = 40,
    CherryBark = 41,
    CrystalWarm = 42,
}

/// 紧凑连续 3D 扁平字节体积（1 字节/格，四周内置 1 格哨兵空边）。
/// 彻底消除 `HashMap` 哈希开销，支持百万级体素毫秒级构建、隐藏面剔除与 4 级逐顶点 AO 烘焙。
struct VoxelVolume {
    ox: i32,
    oy: i32,
    oz: i32,
    sx: usize,
    sy: usize,
    sz: usize,
    stride_y: usize,
    stride_z: usize,
    cells: Vec<u8>,
    count: usize,
    min_ix: usize,
    max_ix: usize,
    min_iy: usize,
    max_iy: usize,
    min_iz: usize,
    max_iz: usize,
}

impl VoxelVolume {
    /// 按含端点的整数包围盒创建体积（内部自动在六面各追加 1 格哨兵空边）
    fn new(min_x: i32, max_x: i32, min_y: i32, max_y: i32, min_z: i32, max_z: i32) -> Self {
        let sx = (max_x - min_x + 3) as usize;
        let sy = (max_y - min_y + 3) as usize;
        let sz = (max_z - min_z + 3) as usize;
        Self {
            ox: min_x - 1,
            oy: min_y - 1,
            oz: min_z - 1,
            sx,
            sy,
            sz,
            stride_y: sx,
            stride_z: sx * sy,
            cells: vec![0u8; sx * sy * sz],
            count: 0,
            min_ix: sx,
            max_ix: 0,
            min_iy: sy,
            max_iy: 0,
            min_iz: sz,
            max_iz: 0,
        }
    }

    #[inline]
    fn idx_checked(&self, x: i32, y: i32, z: i32) -> Option<(usize, usize, usize, usize)> {
        let ix = x - self.ox;
        let iy = y - self.oy;
        let iz = z - self.oz;
        if ix <= 0 || iy <= 0 || iz <= 0 {
            return None;
        }
        let (ix, iy, iz) = (ix as usize, iy as usize, iz as usize);
        if ix >= self.sx - 1 || iy >= self.sy - 1 || iz >= self.sz - 1 {
            return None;
        }
        Some((iz * self.stride_z + iy * self.stride_y + ix, ix, iy, iz))
    }

    #[inline]
    fn set(&mut self, x: i32, y: i32, z: i32, kind: VoxelKind) {
        if let Some((idx, ix, iy, iz)) = self.idx_checked(x, y, z) {
            if self.cells[idx] == 0 {
                self.count += 1;
                if ix < self.min_ix {
                    self.min_ix = ix;
                }
                if ix > self.max_ix {
                    self.max_ix = ix;
                }
                if iy < self.min_iy {
                    self.min_iy = iy;
                }
                if iy > self.max_iy {
                    self.max_iy = iy;
                }
                if iz < self.min_iz {
                    self.min_iz = iz;
                }
                if iz > self.max_iz {
                    self.max_iz = iz;
                }
            }
            self.cells[idx] = kind as u8;
        }
    }

    #[inline]
    fn set_if_empty(&mut self, x: i32, y: i32, z: i32, kind: VoxelKind) {
        if let Some((idx, ix, iy, iz)) = self.idx_checked(x, y, z)
            && self.cells[idx] == 0
        {
            self.cells[idx] = kind as u8;
            self.count += 1;
            if ix < self.min_ix {
                self.min_ix = ix;
            }
            if ix > self.max_ix {
                self.max_ix = ix;
            }
            if iy < self.min_iy {
                self.min_iy = iy;
            }
            if iy > self.max_iy {
                self.max_iy = iy;
            }
            if iz < self.min_iz {
                self.min_iz = iz;
            }
            if iz > self.max_iz {
                self.max_iz = iz;
            }
        }
    }

    #[inline]
    fn clear(&mut self, x: i32, y: i32, z: i32) {
        if let Some((idx, _, _, _)) = self.idx_checked(x, y, z)
            && self.cells[idx] != 0
        {
            self.cells[idx] = 0;
            self.count -= 1;
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.count
    }

    /// 线性缓存友好遍历活跃包围盒，完成隐藏面剔除、冬季自动覆雪与 4 级逐顶点 AO 烘焙
    fn to_mesh(&self, season: Season, voxel_size: f32) -> MeshData {
        if self.count == 0 {
            return MeshData::new(Vec::new(), Vec::new());
        }

        let sy_s = self.stride_y as isize;
        let sz_s = self.stride_z as isize;
        let cells = &self.cells;

        // 六向法线、四顶点坐标偏移、切向轴 U / V 对应的线性步长
        type FaceDef = ([i32; 3], [[f32; 3]; 4], [i32; 3], isize, isize, isize);
        let faces: [FaceDef; 6] = [
            // +Y 顶面
            ([0, 1, 0], [[0.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]], [1, 0, 0], sy_s, 1, -sz_s),
            // -Y 底面
            ([0, -1, 0], [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 1.0], [0.0, 0.0, 1.0]], [1, 0, 0], -sy_s, 1, sz_s),
            // +X 右面
            ([1, 0, 0], [[1.0, 0.0, 1.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [1.0, 1.0, 1.0]], [0, 0, -1], 1, -sz_s, sy_s),
            // -X 左面
            ([-1, 0, 0], [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 1.0], [0.0, 1.0, 0.0]], [0, 0, 1], -1, sz_s, sy_s),
            // +Z 前面
            ([0, 0, 1], [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 1.0, 1.0]], [1, 0, 0], sz_s, 1, sy_s),
            // -Z 背面
            ([0, 0, -1], [[1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]], [-1, 0, 0], -sz_s, -1, sy_s),
        ];
        const CORNER_SIGNS: [(isize, isize); 4] = [(-1, -1), (1, -1), (1, 1), (-1, 1)];
        const AO_CURVE: [f32; 4] = [0.46, 0.67, 0.85, 1.0];
        const UVS: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];

        let est_faces = (self.count / 4).max(64);
        let mut vertices = Vec::with_capacity(est_faces * 4);
        let mut indices = Vec::with_capacity(est_faces * 6);

        let is_winter = season == Season::Winter;
        for iz in self.min_iz..=self.max_iz {
            let z = self.oz + iz as i32;
            let z_off = iz * self.stride_z;
            for iy in self.min_iy..=self.max_iy {
                let y = self.oy + iy as i32;
                let yz_off = z_off + iy * self.stride_y;
                for ix in self.min_ix..=self.max_ix {
                    let idx = yz_off + ix;
                    let raw = cells[idx];
                    if raw == 0 {
                        continue;
                    }
                    let idx_i = idx as isize;
                    // 快速跳过被 6 邻居完全包裹的内部实心方块（减少 85%+ 内核体素开销）
                    if cells[(idx_i + 1) as usize] != 0
                        && cells[(idx_i - 1) as usize] != 0
                        && cells[(idx_i + sy_s) as usize] != 0
                        && cells[(idx_i - sy_s) as usize] != 0
                        && cells[(idx_i + sz_s) as usize] != 0
                        && cells[(idx_i - sz_s) as usize] != 0
                    {
                        continue;
                    }

                    let x = self.ox + ix as i32;
                    let kind = decode_kind(raw);
                    let top_exposed = cells[(idx_i + sy_s) as usize] == 0;
                    let snow_top = is_winter
                        && top_exposed
                        && matches!(
                            kind,
                            VoxelKind::Grass
                                | VoxelKind::LushGrass
                                | VoxelKind::Roof
                                | VoxelKind::SlateRoof
                                | VoxelKind::CopperRoof
                                | VoxelKind::MossStone
                                | VoxelKind::PathStone
                                | VoxelKind::PineLeaf
                                | VoxelKind::LeafHero
                                | VoxelKind::LeafHeroLight
                                | VoxelKind::LeafAlt
                        );
                    let base_rgb = voxel_linear_color(kind, season, x, y, z);
                    let snow_rgb = if snow_top { voxel_linear_color(VoxelKind::SnowCap, season, x, y, z) } else { base_rgb };

                    for &(n, corners, u_axis, n_step, u_step, v_step) in &faces {
                        let n_idx = idx_i + n_step;
                        if cells[n_idx as usize] != 0 {
                            continue;
                        }

                        let face_rgb = if snow_top && n[1] > 0 { snow_rgb } else { base_rgb };
                        let face_tint = if n[1] > 0 {
                            1.05
                        } else if n[1] < 0 {
                            0.79
                        } else {
                            0.96
                        };

                        let mut ao_vals = [1.0_f32; 4];
                        let base_idx = vertices.len() as u32;
                        let normal_f = [n[0] as f32, n[1] as f32, n[2] as f32];
                        let tangent_f = [u_axis[0] as f32, u_axis[1] as f32, u_axis[2] as f32, 1.0];

                        for ci in 0..4 {
                            let (su, sv) = CORNER_SIGNS[ci];
                            let du = u_step * su;
                            let dv = v_step * sv;
                            let s1 = cells[(n_idx + du) as usize] != 0;
                            let s2 = cells[(n_idx + dv) as usize] != 0;
                            let c = cells[(n_idx + du + dv) as usize] != 0;
                            let occ_lvl = if s1 && s2 { 0 } else { 3 - usize::from(s1) - usize::from(s2) - usize::from(c) };
                            let ao = AO_CURVE[occ_lvl];
                            ao_vals[ci] = ao;

                            let gain = ao * face_tint;
                            vertices.push(Vertex3D {
                                position: [
                                    (x as f32 + corners[ci][0]) * voxel_size,
                                    (y as f32 + corners[ci][1]) * voxel_size,
                                    (z as f32 + corners[ci][2]) * voxel_size,
                                ],
                                normal: normal_f,
                                tangent: tangent_f,
                                uv: UVS[ci],
                                color: [face_rgb[0] * gain, face_rgb[1] * gain, face_rgb[2] * gain, 1.0],
                            });
                        }

                        if ao_vals[0] + ao_vals[2] > ao_vals[1] + ao_vals[3] {
                            indices.extend_from_slice(&[base_idx, base_idx + 1, base_idx + 2, base_idx, base_idx + 2, base_idx + 3]);
                        } else {
                            indices.extend_from_slice(&[base_idx + 1, base_idx + 2, base_idx + 3, base_idx + 1, base_idx + 3, base_idx]);
                        }
                    }
                }
            }
        }

        MeshData::new(vertices, indices)
    }
}

fn decode_kind(raw: u8) -> VoxelKind {
    match raw {
        1 => VoxelKind::Grass,
        2 => VoxelKind::LushGrass,
        3 => VoxelKind::Dirt,
        4 => VoxelKind::Stone,
        5 => VoxelKind::DarkStone,
        6 => VoxelKind::MossStone,
        7 => VoxelKind::PathStone,
        8 => VoxelKind::Riverbed,
        9 => VoxelKind::Crystal,
        10 => VoxelKind::Wood,
        11 => VoxelKind::DarkWood,
        12 => VoxelKind::Plank,
        13 => VoxelKind::Roof,
        14 => VoxelKind::RoofTrim,
        15 => VoxelKind::Plaster,
        16 => VoxelKind::LeafHero,
        17 => VoxelKind::LeafHeroLight,
        18 => VoxelKind::LeafAlt,
        19 => VoxelKind::PineLeaf,
        20 => VoxelKind::FlowerA,
        21 => VoxelKind::FlowerB,
        22 => VoxelKind::FlowerC,
        23 => VoxelKind::Vine,
        24 => VoxelKind::SnowCap,
        25 => VoxelKind::Chimney,
        26 => VoxelKind::Sail,
        27 => VoxelKind::LilyPad,
        28 => VoxelKind::Foam,
        29 => VoxelKind::Reed,
        30 => VoxelKind::Mushroom,
        31 => VoxelKind::CopperRoof,
        32 => VoxelKind::GoldTrim,
        33 => VoxelKind::Brick,
        34 => VoxelKind::SlateRoof,
        35 => VoxelKind::WetWood,
        36 => VoxelKind::FabricRed,
        37 => VoxelKind::FabricCream,
        38 => VoxelKind::LanternPaper,
        39 => VoxelKind::CropGold,
        40 => VoxelKind::Pumpkin,
        41 => VoxelKind::CherryBark,
        _ => VoxelKind::CrystalWarm,
    }
}

#[inline]
fn cell_hash(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x.wrapping_mul(374_761_393))
        ^ (y.wrapping_mul(668_265_263))
        ^ (z.wrapping_mul(2_147_483_647_i32));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    let u = ((h ^ (h >> 16)) as u32) & 0xffff;
    (u as f32) / 65535.0
}

#[inline]
fn srgb_hex_to_lin(hex: u32) -> [f32; 3] {
    let c = aureole_3d::color_to_linear_rgba(Color::hex(hex));
    [c[0], c[1], c[2]]
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn voxel_linear_color(kind: VoxelKind, season: Season, x: i32, y: i32, z: i32) -> [f32; 3] {
    let h = cell_hash(x, y, z);
    let jitter = 0.93 + h * 0.14;
    let base = match kind {
        VoxelKind::Grass => match season {
            Season::Spring => lerp3(srgb_hex_to_lin(0x60b650), srgb_hex_to_lin(0x88d464), h),
            Season::Summer => lerp3(srgb_hex_to_lin(0x348f44), srgb_hex_to_lin(0x52ad54), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0xb68638), srgb_hex_to_lin(0xd49f44), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xdfeefa), srgb_hex_to_lin(0xf3f9ff), h),
        },
        VoxelKind::LushGrass => match season {
            Season::Spring => lerp3(srgb_hex_to_lin(0x4ba246), srgb_hex_to_lin(0x6ec056), h),
            Season::Summer => lerp3(srgb_hex_to_lin(0x267a3b), srgb_hex_to_lin(0x3e9a4c), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0x9a6d2b), srgb_hex_to_lin(0xb98537), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xd1e4f4), srgb_hex_to_lin(0xe8f3fc), h),
        },
        VoxelKind::Dirt => match season {
            Season::Winter => lerp3(srgb_hex_to_lin(0x76665b), srgb_hex_to_lin(0x887669), h),
            _ => lerp3(srgb_hex_to_lin(0x825536), srgb_hex_to_lin(0x9c6b46), h),
        },
        VoxelKind::Stone => lerp3(srgb_hex_to_lin(0x727982), srgb_hex_to_lin(0x8d959f), h),
        VoxelKind::DarkStone => lerp3(srgb_hex_to_lin(0x464e5a), srgb_hex_to_lin(0x5c6472), h),
        VoxelKind::MossStone => match season {
            Season::Winter => lerp3(srgb_hex_to_lin(0x9db2c2), srgb_hex_to_lin(0xb8cad8), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0x7d7c60), srgb_hex_to_lin(0x948d63), h),
            _ => lerp3(srgb_hex_to_lin(0x587c5a), srgb_hex_to_lin(0x6f946d), h),
        },
        VoxelKind::PathStone => lerp3(srgb_hex_to_lin(0xbbb2a2), srgb_hex_to_lin(0xd2cab9), h),
        VoxelKind::Riverbed => match season {
            Season::Winter => lerp3(srgb_hex_to_lin(0x62a0c6), srgb_hex_to_lin(0x82bddc), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0x20768a), srgb_hex_to_lin(0x3494a6), h),
            _ => lerp3(srgb_hex_to_lin(0x148aa8), srgb_hex_to_lin(0x2cb4ce), h),
        },
        VoxelKind::Crystal => match season {
            Season::Autumn => srgb_hex_to_lin(0xffa83c),
            Season::Spring => srgb_hex_to_lin(0x5ae6ff),
            _ => srgb_hex_to_lin(0x4ee0fa),
        },
        VoxelKind::CrystalWarm => match season {
            Season::Winter => srgb_hex_to_lin(0x9ecaff),
            Season::Spring => srgb_hex_to_lin(0xf48cff),
            _ => srgb_hex_to_lin(0xffbe4a),
        },
        VoxelKind::Wood => lerp3(srgb_hex_to_lin(0x7c5132), srgb_hex_to_lin(0x966540), h),
        VoxelKind::DarkWood => lerp3(srgb_hex_to_lin(0x4d311d), srgb_hex_to_lin(0x634128), h),
        VoxelKind::WetWood => lerp3(srgb_hex_to_lin(0x3b2517), srgb_hex_to_lin(0x523522), h),
        VoxelKind::CherryBark => lerp3(srgb_hex_to_lin(0x4a2e2c), srgb_hex_to_lin(0x633f3b), h),
        VoxelKind::Plank => lerp3(srgb_hex_to_lin(0xb98550), srgb_hex_to_lin(0xcc9962), h),
        VoxelKind::Roof => match season {
            Season::Winter => lerp3(srgb_hex_to_lin(0xbe5c4a), srgb_hex_to_lin(0xd47664), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0x8e382a), srgb_hex_to_lin(0xa84635), h),
            _ => lerp3(srgb_hex_to_lin(0xb84836), srgb_hex_to_lin(0xd05c45), h),
        },
        VoxelKind::RoofTrim => lerp3(srgb_hex_to_lin(0x553622), srgb_hex_to_lin(0x6b452d), h),
        VoxelKind::SlateRoof => lerp3(srgb_hex_to_lin(0x3e5268), srgb_hex_to_lin(0x526a84), h),
        VoxelKind::CopperRoof => lerp3(srgb_hex_to_lin(0x3d8b7d), srgb_hex_to_lin(0x58a898), h),
        VoxelKind::GoldTrim => lerp3(srgb_hex_to_lin(0xdca834), srgb_hex_to_lin(0xf5c852), h),
        VoxelKind::Brick => lerp3(srgb_hex_to_lin(0x9c4634), srgb_hex_to_lin(0xb85942), h),
        VoxelKind::Plaster => lerp3(srgb_hex_to_lin(0xf5ecda), srgb_hex_to_lin(0xe8dac4), h),
        VoxelKind::FabricRed => lerp3(srgb_hex_to_lin(0xc83e34), srgb_hex_to_lin(0xe25446), h),
        VoxelKind::FabricCream => lerp3(srgb_hex_to_lin(0xf6eedf), srgb_hex_to_lin(0xeae0cc), h),
        VoxelKind::LanternPaper => srgb_hex_to_lin(0xffe19c),
        VoxelKind::CropGold => match season {
            Season::Winter => lerp3(srgb_hex_to_lin(0xb8aa88), srgb_hex_to_lin(0xd6ccb4), h),
            Season::Spring => lerp3(srgb_hex_to_lin(0x7cc44c), srgb_hex_to_lin(0x9cd864), h),
            _ => lerp3(srgb_hex_to_lin(0xdca832), srgb_hex_to_lin(0xf2c64c), h),
        },
        VoxelKind::Pumpkin => lerp3(srgb_hex_to_lin(0xde6e1e), srgb_hex_to_lin(0xf2862e), h),
        VoxelKind::LeafHero => match season {
            Season::Spring => lerp3(srgb_hex_to_lin(0xee6c9e), srgb_hex_to_lin(0xffa6c6), h),
            Season::Summer => lerp3(srgb_hex_to_lin(0x22843c), srgb_hex_to_lin(0x42ae4e), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0xd63c20), srgb_hex_to_lin(0xf27628), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xbdd2e6), srgb_hex_to_lin(0xe4f0fc), h),
        },
        VoxelKind::LeafHeroLight => match season {
            Season::Spring => lerp3(srgb_hex_to_lin(0xffb4d2), srgb_hex_to_lin(0xffe0ee), h),
            Season::Summer => lerp3(srgb_hex_to_lin(0x4eb854), srgb_hex_to_lin(0x7cd46c), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0xf69828), srgb_hex_to_lin(0xffc644), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xdff0fc), srgb_hex_to_lin(0xf6fbff), h),
        },
        VoxelKind::LeafAlt => match season {
            Season::Spring => lerp3(srgb_hex_to_lin(0x68c25a), srgb_hex_to_lin(0x98dc78), h),
            Season::Summer => lerp3(srgb_hex_to_lin(0x2e9448), srgb_hex_to_lin(0x56bc5e), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0xe2a024), srgb_hex_to_lin(0xffcc42), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xcce0f2), srgb_hex_to_lin(0xeef6fe), h),
        },
        VoxelKind::PineLeaf => match season {
            Season::Spring => lerp3(srgb_hex_to_lin(0x286f4c), srgb_hex_to_lin(0x3a8c5e), h),
            Season::Summer => lerp3(srgb_hex_to_lin(0x1f6242), srgb_hex_to_lin(0x307c52), h),
            Season::Autumn => lerp3(srgb_hex_to_lin(0x3a6440), srgb_hex_to_lin(0x527c4a), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0x4b747a), srgb_hex_to_lin(0x6d9398), h),
        },
        VoxelKind::FlowerA => match season {
            Season::Winter => srgb_hex_to_lin(0xeaf5ff),
            Season::Autumn => srgb_hex_to_lin(0xf06238),
            _ => srgb_hex_to_lin(0xff6b9d),
        },
        VoxelKind::FlowerB => match season {
            Season::Winter => srgb_hex_to_lin(0xdbeeff),
            _ => srgb_hex_to_lin(0xffd24c),
        },
        VoxelKind::FlowerC => match season {
            Season::Winter => srgb_hex_to_lin(0xe4f2ff),
            Season::Autumn => srgb_hex_to_lin(0xff9b40),
            _ => srgb_hex_to_lin(0xa07cff),
        },
        VoxelKind::Vine => match season {
            Season::Autumn => lerp3(srgb_hex_to_lin(0x9c6e2e), srgb_hex_to_lin(0xb88438), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0x92b4c8), srgb_hex_to_lin(0xbcd6e6), h),
            _ => lerp3(srgb_hex_to_lin(0x388844), srgb_hex_to_lin(0x52a656), h),
        },
        VoxelKind::SnowCap => lerp3(srgb_hex_to_lin(0xe8f3fc), srgb_hex_to_lin(0xf9fcff), h),
        VoxelKind::Chimney => lerp3(srgb_hex_to_lin(0x6a6e76), srgb_hex_to_lin(0x828892), h),
        VoxelKind::Sail => lerp3(srgb_hex_to_lin(0xf7efe0), srgb_hex_to_lin(0xeadcc6), h),
        VoxelKind::LilyPad => match season {
            Season::Autumn => lerp3(srgb_hex_to_lin(0x6e8836), srgb_hex_to_lin(0x8c9e42), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xb8d8e8), srgb_hex_to_lin(0xd4eaf6), h),
            _ => lerp3(srgb_hex_to_lin(0x2e9248), srgb_hex_to_lin(0x48b45c), h),
        },
        VoxelKind::Foam => lerp3(srgb_hex_to_lin(0xd6f4ff), srgb_hex_to_lin(0xf4fbff), h),
        VoxelKind::Reed => match season {
            Season::Autumn => lerp3(srgb_hex_to_lin(0xb89642), srgb_hex_to_lin(0xd4b054), h),
            Season::Winter => lerp3(srgb_hex_to_lin(0xa8bcc8), srgb_hex_to_lin(0xc8dae4), h),
            _ => lerp3(srgb_hex_to_lin(0x469648), srgb_hex_to_lin(0x62b058), h),
        },
        VoxelKind::Mushroom => lerp3(srgb_hex_to_lin(0xd64538), srgb_hex_to_lin(0xec624e), h),
    };
    if matches!(
        kind,
        VoxelKind::Crystal
            | VoxelKind::CrystalWarm
            | VoxelKind::FlowerA
            | VoxelKind::FlowerB
            | VoxelKind::FlowerC
            | VoxelKind::Foam
            | VoxelKind::LanternPaper
    ) {
        base
    } else {
        [base[0] * jitter, base[1] * jitter, base[2] * jitter]
    }
}

#[inline]
fn island_contour(fx: f32, fz: f32) -> f32 {
    let ang = fz.atan2(fx);
    73.0 + (ang * 2.0 + 0.4).sin() * 4.4 + (ang * 3.0 - 0.8).cos() * 3.2 + (ang * 5.0 + 1.1).sin() * 1.8
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 点到线段的最短距离（用于平滑雕刻蜿蜒溪流与鹅卵石园路）
#[inline]
fn dist_to_seg(px: f32, pz: f32, ax: f32, az: f32, bx: f32, bz: f32) -> f32 {
    let vx = bx - ax;
    let vz = bz - az;
    let wx = px - ax;
    let wz = pz - az;
    let len2 = (vx * vx + vz * vz).max(1e-6);
    let t = ((wx * vx + wz * vz) / len2).clamp(0.0, 1.0);
    let dx = px - (ax + vx * t);
    let dz = pz - (az + vz * t);
    (dx * dx + dz * dz).sqrt()
}

/// 采样主岛上某 `(x, z)` 处的自然地形高度（不含水体雕刻），便于建筑、树木、灯笼严丝合缝贴地
fn sample_land_top_y(x: i32, z: i32) -> i32 {
    let fx = x as f32;
    let fz = z as f32;
    let d = (fx * fx + fz * fz).sqrt();
    let contour = island_contour(fx, fz);
    let edge_t = (1.0 - d / contour).clamp(0.0, 1.0);

    let mut h = 2.8 + (fx * 0.052).sin() * (fz * 0.046).cos() * 1.6 + edge_t * 1.4;

    // 1. 西北偏西风车石丘平台 (-46, -17) -> 高程 19
    let d_mill = ((fx + 46.0).powi(2) + (fz + 17.0).powi(2)).sqrt();
    let mill_w = 1.0 - smoothstep(12.0, 22.5, d_mill);
    h = h * (1.0 - mill_w) + 19.0 * mill_w;

    // 2. 中北向阳木屋梯田 (+7, -27) -> 高程 14
    let d_cot = (((fx - 7.0) / 24.5).powi(2) + ((fz + 27.0) / 20.0).powi(2)).sqrt();
    let cot_w = 1.0 - smoothstep(0.76, 1.15, d_cot);
    h = h * (1.0 - cot_w) + 14.0 * cot_w;

    // 3. 东侧古树花坡 (+44, -4) -> 高程 8
    let d_tree = ((fx - 44.0).powi(2) + (fz + 4.0).powi(2)).sqrt();
    let tree_w = 1.0 - smoothstep(10.0, 24.0, d_tree);
    h = h.max(3.5 + tree_w * 4.5);

    // 4. 北山泉源头高台 (-19, -43) -> 高程 13
    let d_spr = ((fx + 19.0).powi(2) + (fz + 43.0).powi(2)).sqrt();
    let spr_w = 1.0 - smoothstep(7.0, 17.0, d_spr);
    h = h.max(3.5 + spr_w * 9.8);

    // 5. 西南崖边观景凉亭平台 (-42, +32) -> 高程 7
    let d_gaz = ((fx + 42.0).powi(2) + (fz - 32.0).powi(2)).sqrt();
    let gaz_w = 1.0 - smoothstep(9.0, 17.0, d_gaz);
    h = h * (1.0 - gaz_w) + 7.0 * gaz_w;

    // 6. 溪畔水车磨坊台地 (-28, -4) -> 高程 4（紧贴溪流西岸，与水车轮留足间距）
    let d_wm = ((fx + 28.0).powi(2) + (fz + 4.0).powi(2)).sqrt();
    let wm_w = 1.0 - smoothstep(6.5, 13.5, d_wm);
    h = h * (1.0 - wm_w) + 4.0 * wm_w;

    // 7. 边缘微收敛形成柔和崖缘
    if edge_t < 0.14 {
        h *= 0.65 + (edge_t / 0.14) * 0.35;
    }
    h.round() as i32
}

/// 构建主浮空岛地形（约 60万+ 体素：倒锥层理浮岩、双色发光晶簇、多层石砌梯田、山泉溪谷、
/// 翡翠深潭、鹅卵石园路、田园菜园、花园石井、围栏花架与贴崖垂蔓）
fn build_main_island_terrain() -> (VoxelVolume, Vec<(i32, i32, i32)>, i32) {
    let mut vol = VoxelVolume::new(-82, 82, -82, 44, -82, 82);
    let mut water_cells = Vec::with_capacity(9500);
    let mut cliff_lip_z = 64_i32;

    // 预计算园路折线段（风车石丘 -> 木屋石阶 -> 水车磨坊 -> 观景凉亭 -> 石拱桥西口 -> 石拱桥东口 -> 木栈桥）
    let path_segs: [(f32, f32, f32, f32); 9] = [
        (-36.0, -5.0, -24.0, -7.0),
        (-24.0, -7.0, -4.0, -8.5),
        (-4.0, -8.5, 7.0, -9.5),
        (-4.0, -8.5, -18.0, 14.0),
        (-18.0, 14.0, -16.0, 40.0),
        (-18.0, 14.0, -34.0, 26.0),
        (-34.0, 26.0, -16.0, 40.0),
        (23.0, 40.0, 33.0, 20.0),
        (17.0, -14.0, 28.0, -22.0),
    ];

    for x in -80_i32..=80 {
        for z in -80_i32..=80 {
            let fx = x as f32;
            let fz = z as f32;
            let d = (fx * fx + fz * fz).sqrt();
            let contour = island_contour(fx, fz);
            if d > contour {
                continue;
            }
            let edge_t = (1.0 - d / contour).clamp(0.0, 1.0);

            // 记录主瀑布出水口中心线 x = 5 处的精确悬崖外缘 Z
            if x == 5 && z > cliff_lip_z {
                cliff_lip_z = z;
            }

            // 倒锥浮岩底深：主峰 + 4 处自然岩柱尖刺 + 地质阶梯层理，最深至 y = -76
            let crag_a = ((fx * 0.14).sin() * (fz * 0.13).cos() * 7.2).abs();
            let crag_b = ((fx * 0.08 - fz * 0.10).cos() * 5.0).abs();
            let spire_bonus = if d < 25.0 { (1.0 - d / 25.0).powf(1.3) * 16.5 } else { 0.0 };
            let sub_spire_e = if ((fx - 29.0).powi(2) + (fz - 12.0).powi(2)).sqrt() < 15.0 { 9.5 } else { 0.0 };
            let sub_spire_w = if ((fx + 31.0).powi(2) + (fz - 16.0).powi(2)).sqrt() < 14.5 { 8.4 } else { 0.0 };
            let sub_spire_n = if ((fx + 8.0).powi(2) + (fz + 34.0).powi(2)).sqrt() < 13.0 { 7.6 } else { 0.0 };
            let depth = (edge_t.powf(0.73) * 56.0 + spire_bonus + sub_spire_e + sub_spire_w + sub_spire_n + crag_a + crag_b).round() as i32;
            let bottom_y = (-depth.max(3)).max(-76);

            // 判定水系：上层山泉 -> 蜿蜒溪谷（流经水车东侧） -> 翡翠主池塘 -> 南崖溢流瀑布槽
            let d_spring = ((fx + 19.0).powi(2) + (fz + 43.0).powi(2)).sqrt();
            let in_spring = d_spring <= 7.4;

            let d_stream = dist_to_seg(fx, fz, -19.0, -37.0, -17.0, -16.0)
                .min(dist_to_seg(fx, fz, -17.0, -16.0, -15.5, -5.0))
                .min(dist_to_seg(fx, fz, -15.5, -5.0, -10.5, 5.0));
            let in_stream = d_stream <= 3.9 && (-39..=7).contains(&z);

            let pond_wiggle = (fx * 0.12).sin() * 0.055 + (fz * 0.11).cos() * 0.055;
            let d_pond = (((fx - 5.0) / 23.5).powi(2) + ((fz - 20.0) / 18.0).powi(2)).sqrt() + pond_wiggle;
            let in_pond = d_pond <= 1.0;

            let channel_center = 5.0 + ((fz - 38.0) * 0.075).sin() * 1.9;
            let in_outflow = z >= 31 && (fx - channel_center).abs() <= 6.6;

            let land_y = sample_land_top_y(x, z);
            let mut top_y = land_y;
            let mut is_water_bed = false;

            if in_pond {
                let bed_depth = (1.0 - d_pond).clamp(0.0, 1.0);
                top_y = (-2.0 - bed_depth * 6.0).round() as i32;
                water_cells.push((x, 0, z));
                is_water_bed = true;
            } else if in_outflow {
                let edge_dist = (fx - channel_center).abs();
                top_y = if edge_dist > 5.3 { -1 } else { -3 };
                water_cells.push((x, 0, z));
                is_water_bed = true;
            } else if in_spring {
                top_y = 7;
                water_cells.push((x, 10, z));
                is_water_bed = true;
            } else if in_stream {
                let t = ((fz + 37.0) / 42.0).clamp(0.0, 1.0);
                // 溪流在 z = -7（水车处）形成明显阶梯跌水
                let surf_y = if z < -8 {
                    (9.0 - t * 6.5).round() as i32
                } else {
                    (2.8 * (1.0 - ((fz + 8.0) / 14.0).clamp(0.0, 1.0))).round() as i32
                };
                top_y = surf_y - 3;
                water_cells.push((x, surf_y, z));
                is_water_bed = true;
            }

            // 判定鹅卵石小径（避开水域）
            let on_path = !is_water_bed
                && path_segs.iter().any(|&(ax, az, bx, bz)| dist_to_seg(fx, fz, ax, az, bx, bz) <= 2.6);

            // 判定梯田斜坡挡土石墙
            let d_cot_ell = (((fx - 7.0) / 24.5).powi(2) + ((fz + 27.0) / 20.0).powi(2)).sqrt();
            let d_mill_r = ((fx + 46.0).powi(2) + (fz + 17.0).powi(2)).sqrt();
            let d_gaz_r = ((fx + 42.0).powi(2) + (fz - 32.0).powi(2)).sqrt();
            let near_terrace_wall = !is_water_bed
                && ((d_cot_ell > 0.78 && d_cot_ell < 1.12)
                    || (d_mill_r > 12.6 && d_mill_r < 20.0)
                    || (d_gaz_r > 9.4 && d_gaz_r < 14.5));

            // 菜园区域（木屋东侧 +24..+37, -34..-22）
            let in_garden = !is_water_bed && (24..=36).contains(&x) && (-34..=-23).contains(&z);

            let h_top = cell_hash(x, top_y, z);
            for y in bottom_y..=top_y {
                let kind = if is_water_bed && y >= top_y - 1 {
                    if h_top > 0.82 { VoxelKind::MossStone } else { VoxelKind::Riverbed }
                } else if y == top_y {
                    if in_garden {
                        if (x - 24) % 3 == 0 { VoxelKind::PathStone } else { VoxelKind::Dirt }
                    } else if on_path {
                        if h_top > 0.28 { VoxelKind::PathStone } else { VoxelKind::Stone }
                    } else if (near_terrace_wall && h_top > 0.62) || (edge_t < 0.08 && h_top > 0.58) {
                        VoxelKind::MossStone
                    } else if h_top > 0.55 {
                        VoxelKind::LushGrass
                    } else {
                        VoxelKind::Grass
                    }
                } else if y >= top_y - 3 {
                    if near_terrace_wall { VoxelKind::Stone } else { VoxelKind::Dirt }
                } else if y == top_y - 4 && h_top > 0.48 {
                    VoxelKind::Dirt
                } else if y <= bottom_y + 4 && edge_t > 0.34 && cell_hash(x / 3, y / 3, z / 3) > 0.78 {
                    if (x + z) % 4 == 0 { VoxelKind::CrystalWarm } else { VoxelKind::Crystal }
                } else if y < bottom_y / 2 {
                    // 地质层理纹理（暗岩中夹浅灰岩层）
                    if (y + x / 7) % 9 == 0 || cell_hash(x, y, z) > 0.79 {
                        VoxelKind::Stone
                    } else {
                        VoxelKind::DarkStone
                    }
                } else if y > -11 && edge_t < 0.22 && cell_hash(x, y, z) > 0.60 {
                    VoxelKind::MossStone
                } else {
                    VoxelKind::Stone
                };
                vol.set(x, y, z, kind);
            }

            // 菜园作物（金麦垄 + 橙南瓜）
            if in_garden && (x - 24) % 3 != 0 && (-33..=-24).contains(&z) {
                if (x + z * 2).rem_euclid(7) == 0 && z > -29 {
                    vol.set(x, top_y + 1, z, VoxelKind::Pumpkin);
                    vol.set(x, top_y + 2, z, VoxelKind::LushGrass);
                } else if cell_hash(x, 211, z) > 0.25 {
                    let ch = 1 + (cell_hash(x, 217, z) * 2.0) as i32;
                    for dy in 1..=ch {
                        vol.set(x, top_y + dy, z, VoxelKind::CropGold);
                    }
                }
            }

            // 贴崖短簇自然垂蔓
            if edge_t > 0.04 && edge_t < 0.14 && bottom_y <= -8 && !in_outflow && z > -42 {
                let cluster = ((fx * 0.25 + fz * 0.22).sin() * 0.5 + 0.5) * cell_hash(x, 73, z);
                if cluster > 0.87 {
                    let vlen = 4 + (cell_hash(x, 19, z) * 9.0) as i32;
                    for dy in 1..=vlen {
                        vol.set(x, bottom_y - dy, z, VoxelKind::Vine);
                    }
                }
            }

            // 池塘漂浮双层大睡莲与多瓣粉红荷花 + 岸边芦苇丛
            if in_pond && (10..=24).contains(&x) && (10..=28).contains(&z) && cell_hash(x, 91, z) > 0.955 {
                for &(dx, dz) in &[
                    (0, 0), (1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, 1), (1, -1),
                ] {
                    vol.set_if_empty(x + dx, 0, z + dz, VoxelKind::LilyPad);
                }
                if cell_hash(x, 37, z) > 0.45 {
                    vol.set(x, 1, z, VoxelKind::FlowerA);
                    vol.set(x + 1, 1, z, VoxelKind::FlowerA);
                    vol.set(x, 2, z, VoxelKind::FlowerB);
                }
            }
            if !is_water_bed && d_pond > 1.0 && d_pond < 1.11 && cell_hash(x, 107, z) > 0.90 {
                let rh = 3 + (cell_hash(x, 5, z) * 5.0) as i32;
                for dy in 1..=rh {
                    vol.set_if_empty(x, top_y + dy, z, VoxelKind::Reed);
                }
            }

            // 草坡野花丛、小蘑菇与苔石点缀（避开建筑地基、菜园、园路与陡崖）
            if !is_water_bed && !on_path && !in_garden && edge_t > 0.12 {
                let near_building = (((fx - 7.0).abs() < 21.0) && ((fz + 27.0).abs() < 18.0))
                    || (((fx + 46.0).powi(2) + (fz + 17.0).powi(2)).sqrt() < 14.5)
                    || (((fx + 42.0).powi(2) + (fz - 32.0).powi(2)).sqrt() < 12.0)
                    || (((fx + 28.0).powi(2) + (fz + 4.0).powi(2)).sqrt() < 11.0);
                if !near_building {
                    let fh = cell_hash(x, 131, z);
                    if fh > 0.974 {
                        let flower = match (x.wrapping_add(z * 3)).rem_euclid(3) {
                            0 => VoxelKind::FlowerA,
                            1 => VoxelKind::FlowerB,
                            _ => VoxelKind::FlowerC,
                        };
                        vol.set_if_empty(x, top_y + 1, z, flower);
                        if fh > 0.988 {
                            vol.set_if_empty(x + 1, top_y + 1, z, VoxelKind::LushGrass);
                            vol.set_if_empty(x, top_y + 2, z, flower);
                        }
                    } else if fh < 0.005 && d_pond > 1.15 {
                        vol.set_if_empty(x, top_y + 1, z, VoxelKind::Plaster);
                        vol.set_if_empty(x, top_y + 2, z, VoxelKind::Mushroom);
                    }
                }
            }
        }
    }

    // 悬崖飞瀑两侧雕塑级苔藓巨岩 + 山泉泉眼岩窟巨石
    for &(bx, bz, rx, ry, rz) in &[
        (-5_i32, cliff_lip_z - 5, 5.4_f32, 5.8_f32, 5.0_f32),
        (17, cliff_lip_z - 5, 5.8, 6.0, 5.4),
        (-9, cliff_lip_z - 12, 4.0, 4.2, 4.0),
        (20, cliff_lip_z - 12, 4.4, 4.3, 4.2),
        (-23, -34, 4.6, 5.2, 4.4),
        (-13, -36, 4.0, 4.6, 3.8),
        (-19, -49, 6.2, 7.0, 4.8),
    ] {
        let base_y = sample_land_top_y(bx, bz);
        let rxi = rx.ceil() as i32 + 1;
        let ryi = ry.ceil() as i32 + 1;
        let rzi = rz.ceil() as i32 + 1;
        for dx in -rxi..=rxi {
            for dy in -2..=ryi {
                for dz in -rzi..=rzi {
                    let norm = ((dx as f32 / rx).powi(2) + (dy as f32 / ry).powi(2) + (dz as f32 / rz).powi(2)).sqrt();
                    if norm <= 1.0 + cell_hash(bx + dx, dy, bz + dz) * 0.16 {
                        let k = if dy >= 3 || cell_hash(bx + dx, dy, bz + dz) > 0.56 {
                            VoxelKind::MossStone
                        } else if dy <= 0 {
                            VoxelKind::DarkStone
                        } else {
                            VoxelKind::Stone
                        };
                        vol.set(bx + dx, base_y + dy, bz + dz, k);
                    }
                }
            }
        }
    }

    // 瀑口细腻碎浪泡（错落点缀，不遮挡水体透射）
    for x in -1..=11 {
        if (x + 1) % 2 == 0 {
            vol.set(x, 0, cliff_lip_z - 1, VoxelKind::Foam);
        }
        if x % 3 != 0 {
            vol.set(x, -1, cliff_lip_z, VoxelKind::Foam);
        }
    }

    // 岛底主锥体挂垂双色发光天空晶簇（突出于岩壁外侧，星夜泛起清澈青金辉光）
    for &(cx, cy, cz, h, warm) in &[
        (0_i32, -66_i32, 2_i32, 12_i32, false),
        (-10, -55, 10, 9, false),
        (14, -53, -7, 9, true),
        (4, -61, 15, 8, false),
        (-15, -48, -14, 7, true),
        (22, -46, 12, 7, false),
    ] {
        let ck = if warm { VoxelKind::CrystalWarm } else { VoxelKind::Crystal };
        for dy in 0..h {
            let r: i32 = if dy < h / 3 { 2 } else if dy < (h * 2) / 3 { 1 } else { 0 };
            for dx in -r..=r {
                for dz in -r..=r {
                    if dx.abs() + dz.abs() <= r {
                        vol.set(cx + dx, cy - dy, cz + dz, ck);
                    }
                }
            }
        }
    }

    // 花园精致石井（木屋西侧庭院 (-11, -26)：圆石井壁 + 双木柱 + 小瓦棚 + 悬绳吊桶）
    let (wx, wz) = (-11_i32, -26_i32);
    let wy = sample_land_top_y(wx, wz);
    for dx in -3_i32..=3 {
        for dz in -3_i32..=3 {
            let r2 = dx * dx + dz * dz;
            if (4..=10).contains(&r2) {
                for dy in 1..=4 {
                    let k = if dy == 4 {
                        VoxelKind::PathStone
                    } else if (dx + dy + dz) % 3 == 0 {
                        VoxelKind::MossStone
                    } else {
                        VoxelKind::Stone
                    };
                    vol.set(wx + dx, wy + dy, wz + dz, k);
                }
            } else if r2 < 4 {
                vol.set(wx + dx, wy + 1, wz + dz, VoxelKind::Riverbed);
            }
        }
    }
    for &dx in &[-3_i32, 3] {
        for dy in 4..=10 {
            vol.set(wx + dx, wy + dy, wz, VoxelKind::DarkWood);
        }
    }
    for dx in -4_i32..=4 {
        vol.set(wx + dx, wy + 9, wz, VoxelKind::Wood);
        for step in 0..=2 {
            vol.set(wx + dx, wy + 10 + step, wz - (2 - step), VoxelKind::Roof);
            vol.set(wx + dx, wy + 10 + step, wz + (2 - step), VoxelKind::Roof);
        }
        vol.set(wx + dx, wy + 13, wz, VoxelKind::RoofTrim);
    }
    // 井绳与小木桶
    for dy in 5..=8 {
        vol.set(wx, wy + dy, wz, VoxelKind::Sail);
    }
    vol.set(wx, wy + 4, wz, VoxelKind::Plank);

    // 菜园四周低矮木栅栏 + 丰收稻草垛
    for x in 23..=37 {
        for &z in &[-35_i32, -22] {
            if z == -22 && (28..=31).contains(&x) {
                continue;
            }
            let gy = sample_land_top_y(x, z);
            if x % 3 == 0 {
                for dy in 1..=3 {
                    vol.set(x, gy + dy, z, VoxelKind::DarkWood);
                }
            } else {
                vol.set(x, gy + 2, z, VoxelKind::Wood);
            }
        }
    }
    for z in -35..=-22 {
        for &x in &[23_i32, 37] {
            let gy = sample_land_top_y(x, z);
            if z % 3 == 0 {
                for dy in 1..=3 {
                    vol.set(x, gy + dy, z, VoxelKind::DarkWood);
                }
            } else {
                vol.set(x, gy + 2, z, VoxelKind::Wood);
            }
        }
    }
    // 风车脚下金黄草垛 (x=-34, z=-25)
    let (hx, hz) = (-34_i32, -25_i32);
    let hy = sample_land_top_y(hx, hz);
    for dy in 0..=4 {
        let r = 3 - dy / 2;
        for dx in -r..=r {
            for dz in -r..=r {
                if dx * dx + dz * dz <= r * r + 1 {
                    vol.set(hx + dx, hy + 1 + dy, hz + dz, VoxelKind::CropGold);
                }
            }
        }
    }

    // 草坡精致木栅栏
    let fence_posts: [(i32, i32); 10] = [
        (-30, 18), (-27, 23), (-24, 28), (-21, 33), (-18, 37),
        (28, -14), (31, -19), (33, -25), (30, -31), (26, -36),
    ];
    for &(fx, fz) in &fence_posts {
        let gy = sample_land_top_y(fx, fz);
        for dy in 1..=4 {
            vol.set(fx, gy + dy, fz, VoxelKind::DarkWood);
        }
    }
    for pair in fence_posts[..5].windows(2).chain(fence_posts[5..].windows(2)) {
        let (ax, az) = pair[0];
        let (bx, bz) = pair[1];
        for step in 1..=5 {
            let t = step as f32 / 6.0;
            let px = (ax as f32 + (bx - ax) as f32 * t).round() as i32;
            let pz = (az as f32 + (bz - az) as f32 * t).round() as i32;
            let gy = sample_land_top_y(px, pz);
            vol.set(px, gy + 2, pz, VoxelKind::Wood);
            vol.set(px, gy + 3, pz, VoxelKind::Wood);
        }
    }

    (vol, water_cells, cliff_lip_z)
}

/// 独立构建超高精细石拱木桥（跨度 42 格 x ∈ [-16..=26], z ∈ [36..=44]，双层券石拱 + 砖饰拱圈 + 木板桥面 + 镂空雕花石栏）
fn build_bridge_voxels() -> VoxelVolume {
    let mut vol = VoxelVolume::new(-20, 30, -8, 18, 33, 47);
    let x_min = -16_i32;
    let x_max = 26_i32;
    let mid_x = 5.0_f32;
    let half_span = 21.0_f32;

    for x in x_min..=x_max {
        let u = ((x as f32 - mid_x) / half_span).clamp(-1.0, 1.0);
        let arch = (1.0 - u * u).max(0.0);
        let deck_y = (3.0 + arch * 6.2).round() as i32;

        // 两端厚重石桥墩深入河床与岸基
        if x <= -12 || x >= 22 {
            for y in -6..=deck_y {
                for z in 35..=45 {
                    let k = if y <= -2 || (x + y + z) % 5 == 0 {
                        VoxelKind::DarkStone
                    } else if (x + y + z) % 3 == 0 {
                        VoxelKind::MossStone
                    } else {
                        VoxelKind::Stone
                    };
                    vol.set(x, y, z, k);
                }
            }
        }

        // 双层石券拱底 + 砖红色装饰券肋
        for z in 36..=44 {
            let on_edge = z == 36 || z == 44;
            if on_edge {
                vol.set(x, deck_y - 1, z, VoxelKind::Brick);
                vol.set(x, deck_y - 2, z, VoxelKind::DarkStone);
                if arch < 0.78 {
                    vol.set(x, deck_y - 3, z, VoxelKind::Stone);
                }
                if arch < 0.45 {
                    vol.set(x, deck_y - 4, z, VoxelKind::MossStone);
                }
            } else {
                vol.set(x, deck_y - 1, z, VoxelKind::DarkWood);
                if x % 4 == 0 {
                    vol.set(x, deck_y - 2, z, VoxelKind::DarkWood);
                }
            }
            // 桥面宽木板与防滑横条
            let plank = if (x + z) % 5 == 0 { VoxelKind::Wood } else { VoxelKind::Plank };
            vol.set(x, deck_y, z, plank);
        }

        // 两侧雕花镂空护栏与端头石雕柱墩
        let is_end = x == x_min || x == x_max;
        let is_post = is_end || (x - mid_x as i32).rem_euclid(7) == 0;
        for &rz in &[36_i32, 44] {
            if is_post {
                let post_h = if is_end { 7 } else { 5 };
                for dy in 1..=post_h {
                    let k = if is_end && dy == post_h {
                        VoxelKind::GoldTrim
                    } else if is_end || dy <= 2 {
                        VoxelKind::Stone
                    } else {
                        VoxelKind::DarkWood
                    };
                    vol.set(x, deck_y + dy, rz, k);
                    if is_end && dy <= 4 {
                        vol.set(x, deck_y + dy, if rz == 36 { rz - 1 } else { rz + 1 }, VoxelKind::Stone);
                    }
                }
            } else {
                vol.set(x, deck_y + 1, rz, VoxelKind::Stone);
                if x % 2 == 0 {
                    vol.set(x, deck_y + 2, rz, VoxelKind::DarkWood);
                    vol.set(x, deck_y + 3, rz, VoxelKind::Wood);
                }
                vol.set(x, deck_y + 4, rz, VoxelKind::Wood);
            }
        }
    }
    vol
}

/// 独立构建湖畔木栈桥（东岸延伸至翡翠池塘，带湿木桩、横纵梁、护绳桩、渔网架与台阶）
fn build_pier_voxels() -> VoxelVolume {
    let mut vol = VoxelVolume::new(14, 40, -8, 12, 12, 26);
    for &(px, pz) in &[(17, 14), (17, 21), (23, 14), (23, 21), (29, 14), (29, 21), (35, 14), (35, 21)] {
        for y in -7..=4 {
            let k = if y <= 1 { VoxelKind::WetWood } else { VoxelKind::DarkWood };
            vol.set(px, y, pz, k);
        }
    }
    for x in 17..=36 {
        for z in 14..=21 {
            if z == 14 || z == 21 || x % 3 == 0 {
                vol.set(x, 2, z, VoxelKind::DarkWood);
            }
            let k = if x % 2 == 0 { VoxelKind::Plank } else { VoxelKind::Wood };
            vol.set(x, 3, z, k);
        }
    }
    // 临水栏杆、系船短柱与尾部钓鱼凳
    for x in 23..=35 {
        if x % 3 == 0 {
            vol.set(x, 4, 14, VoxelKind::DarkWood);
            vol.set(x, 5, 14, VoxelKind::DarkWood);
        }
        vol.set(x, 6, 14, VoxelKind::Wood);
    }
    for &(bx, bz) in &[(17, 14), (17, 21)] {
        vol.set(bx, 5, bz, VoxelKind::DarkWood);
        vol.set(bx, 6, bz, VoxelKind::GoldTrim);
    }
    // 栈桥端头小木箱与钓竿
    for dx in 0..=2 {
        for dz in 0..=2 {
            for dy in 4..=6 {
                vol.set(20 + dx, dy, 15 + dz, VoxelKind::Wood);
            }
        }
    }
    vol
}

/// 独立构建系泊在木栈桥旁的双桨体素小木船（随波横纵摇曳）
fn build_rowboat_voxels() -> VoxelVolume {
    let mut vol = VoxelVolume::new(-9, 9, -2, 7, -6, 6);
    for x in -7_i32..=7 {
        let half_w = if x.abs() >= 7 {
            0
        } else if x.abs() == 6 {
            1
        } else if x.abs() == 5 {
            2
        } else {
            3
        };
        for z in -half_w..=half_w {
            vol.set(x, 0, z, VoxelKind::WetWood);
            if z.abs() == half_w || x.abs() >= 5 {
                vol.set(x, 1, z, VoxelKind::DarkWood);
                vol.set(x, 2, z, VoxelKind::Wood);
            }
        }
    }
    // 船头翘尖、鎏金船首饰与双排木座板
    vol.set(7, 3, 0, VoxelKind::DarkWood);
    vol.set(8, 3, 0, VoxelKind::GoldTrim);
    vol.set(-7, 3, 0, VoxelKind::DarkWood);
    for &sx in &[-2_i32, 2] {
        for z in -2..=2 {
            vol.set(sx, 2, z, VoxelKind::Plank);
        }
    }
    // 船侧横放一对木桨
    for k in -4..=2 {
        vol.set(k, 3, 3, VoxelKind::Plank);
    }
    vol.set(-5, 3, 3, VoxelKind::Wood);
    vol
}

/// 在树林体积中放置高精蓬松团簇树冠球（双色调光照层次）
fn add_canopy_puff(
    vol: &mut VoxelVolume,
    cx: i32,
    cy: i32,
    cz: i32,
    rx: f32,
    ry: f32,
    rz: f32,
    main_leaf: VoxelKind,
    light_leaf: VoxelKind,
) {
    let rxi = rx.ceil() as i32;
    let ryi = ry.ceil() as i32;
    let rzi = rz.ceil() as i32;
    for dx in -rxi..=rxi {
        for dy in -ryi..=ryi {
            for dz in -rzi..=rzi {
                let nx = dx as f32 / rx;
                let ny = dy as f32 / ry;
                let nz = dz as f32 / rz;
                let dist = (nx * nx + ny * ny + nz * nz).sqrt();
                let n = (cell_hash(cx + dx, cy + dy, cz + dz) - 0.5) * 0.24;
                if dist + n <= 1.0 {
                    let kind = if dy > 0 && (dx + dy + dz) > 0 && cell_hash(cx + dx, cy + dy, cz + dz) > 0.42 {
                        light_leaf
                    } else {
                        main_leaf
                    };
                    vol.set_if_empty(cx + dx, cy + dy, cz + dz, kind);
                }
            }
        }
    }
}

/// 放置东侧巨型四季古树（粗壮盘根 + 蜿蜒老干 + 7 条分叉主枝 + 15 簇云冠 + 垂落花穗）
fn place_grand_hero_tree(vol: &mut VoxelVolume, rx: i32, ry: i32, rz: i32) {
    // 8 条盘根错节的老树根抓地
    for &(dx, dz, len) in &[
        (-6, 0, 6), (6, 2, 6), (0, -6, 6), (2, 6, 6),
        (-4, 4, 5), (4, -4, 5), (-4, -4, 4), (5, 4, 4),
    ] {
        for step in 0..=len {
            let px = rx + dx * step / len.max(1);
            let pz = rz + dz * step / len.max(1);
            let py = ry + ((len - step) / 2).min(3);
            for oy in -1..=1 {
                vol.set(px, py + oy, pz, VoxelKind::CherryBark);
            }
            if step <= len / 2 {
                vol.set(px + 1, py, pz, VoxelKind::DarkWood);
            }
        }
    }

    // 微倾粗壮主干（高 29 格）
    for y in 0..=29 {
        let lean_x = (-(y as f32) * 0.14).round() as i32;
        let lean_z = ((y as f32) * 0.06).round() as i32;
        let thick: i32 = if y < 6 { 3 } else if y < 18 { 2 } else { 1 };
        for dx in -thick..=thick {
            for dz in -thick..=thick {
                if dx * dx + dz * dz <= thick * thick + 1 {
                    let k = if (dx + y + dz) % 3 == 0 { VoxelKind::DarkWood } else { VoxelKind::CherryBark };
                    vol.set(rx + lean_x + dx, ry + y, rz + lean_z + dz, k);
                }
            }
        }
    }

    // 7 条向四面优雅伸展的主枝
    let branches: [(i32, i32, i32, i32); 7] = [
        (-14, 9, 7, 14),
        (12, 7, -5, 12),
        (-5, 10, -12, 12),
        (9, 5, 12, 12),
        (-10, 12, -2, 10),
        (6, 11, -10, 10),
        (-2, 9, 13, 10),
    ];
    let top_x = rx - 4;
    let top_y = ry + 25;
    let top_z = rz + 2;
    for (bx, by, bz, steps) in branches {
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            let px = top_x + (bx as f32 * t).round() as i32;
            let py = top_y + (by as f32 * t).round() as i32;
            let pz = top_z + (bz as f32 * t).round() as i32;
            vol.set(px, py, pz, VoxelKind::CherryBark);
            if s <= (steps * 2) / 3 {
                vol.set(px, py - 1, pz, VoxelKind::DarkWood);
                vol.set(px + 1, py, pz, VoxelKind::CherryBark);
            }
        }
    }

    // 15 簇层叠丰盈云朵树冠
    let puffs: [(i32, i32, i32, f32, f32, f32); 15] = [
        (0, 35, 0, 12.2, 7.6, 11.8),
        (-12, 32, 5, 10.4, 6.6, 9.4),
        (10, 32, -3, 10.0, 6.4, 9.4),
        (-3, 34, -10, 9.6, 6.4, 9.0),
        (8, 30, 10, 9.4, 6.2, 8.8),
        (-15, 29, -3, 8.0, 5.4, 7.8),
        (3, 40, 2, 9.0, 5.8, 8.4),
        (-8, 39, 0, 7.8, 5.2, 7.8),
        (13, 29, 4, 7.6, 5.0, 7.4),
        (-5, 29, 12, 7.8, 5.2, 7.2),
        (0, 29, -15, 7.2, 4.6, 6.8),
        (7, 36, -9, 7.2, 4.8, 7.0),
        (-10, 35, 9, 7.0, 4.6, 6.6),
        (11, 35, 7, 6.6, 4.4, 6.4),
        (-1, 43, -2, 6.2, 4.0, 6.0),
    ];
    for (ox, oy, oz, rxi, ryi, rzi) in puffs {
        add_canopy_puff(
            vol,
            top_x + ox,
            ry + oy,
            top_z + oz,
            rxi,
            ryi,
            rzi,
            VoxelKind::LeafHero,
            VoxelKind::LeafHeroLight,
        );
    }

    // 树冠底部垂落樱花穗/叶帘
    for &(dx, dz, drop) in &[
        (-15, 7, 6), (-9, 12, 5), (10, 10, 6), (14, -3, 4),
        (-3, -14, 5), (-18, -2, 5), (7, -11, 4), (1, 14, 5),
    ] {
        for dy in 0..drop {
            vol.set_if_empty(top_x + dx, ry + 26 - dy, top_z + dz, VoxelKind::LeafHeroLight);
        }
    }
}

/// 放置高精中号落叶/花树
fn place_medium_tree(
    vol: &mut VoxelVolume,
    rx: i32,
    ry: i32,
    rz: i32,
    leaf_main: VoxelKind,
    leaf_light: VoxelKind,
    height: i32,
) {
    for y in 0..height {
        let lean = if y > height / 2 { 1 } else { 0 };
        vol.set(rx + lean, ry + y, rz, VoxelKind::DarkWood);
        vol.set(rx + lean + 1, ry + y, rz, VoxelKind::Wood);
        if y < height / 2 + 2 {
            vol.set(rx + lean, ry + y, rz + 1, VoxelKind::DarkWood);
        }
    }
    let cy = ry + height + 2;
    add_canopy_puff(vol, rx + 1, cy + 2, rz, 8.2, 5.8, 8.2, leaf_main, leaf_light);
    add_canopy_puff(vol, rx - 4, cy - 1, rz + 3, 6.2, 4.6, 6.2, leaf_main, leaf_light);
    add_canopy_puff(vol, rx + 6, cy - 1, rz - 3, 6.0, 4.6, 6.0, leaf_main, leaf_light);
    add_canopy_puff(vol, rx + 1, cy + 7, rz, 5.4, 4.0, 5.4, leaf_light, leaf_light);
}

/// 放置 7 层尖塔高山针叶松树（星形垂枝 + 锐利尖顶）
fn place_tall_pine(vol: &mut VoxelVolume, rx: i32, ry: i32, rz: i32, height: i32) {
    for y in 0..height {
        vol.set(rx, ry + y, rz, VoxelKind::DarkWood);
        if y < (height * 2) / 3 {
            vol.set(rx + 1, ry + y, rz, VoxelKind::DarkWood);
            vol.set(rx, ry + y, rz + 1, VoxelKind::Wood);
        }
        if y < height / 3 {
            vol.set(rx + 1, ry + y, rz + 1, VoxelKind::DarkWood);
        }
    }
    let tiers = [
        (height / 4, 9.2_f32),
        (height / 4 + 4, 8.0),
        (height / 4 + 8, 6.8),
        (height / 4 + 12, 5.6),
        (height / 4 + 16, 4.4),
        (height / 4 + 20, 3.2),
        (height / 4 + 24, 2.0),
    ];
    for (ty, rad) in tiers {
        if ty > height + 1 {
            continue;
        }
        let ri = rad.ceil() as i32;
        for dy in 0..=3 {
            let r_here = (rad - dy as f32 * 1.15).max(0.7);
            for dx in -ri..=ri {
                for dz in -ri..=ri {
                    let dist = ((dx * dx + dz * dz) as f32).sqrt();
                    let star = 1.0 + ((dz as f32).atan2(dx as f32) * 5.0).cos() * 0.16;
                    if dist <= r_here * star {
                        vol.set_if_empty(rx + dx, ry + ty + dy, rz + dz, VoxelKind::PineLeaf);
                    }
                }
            }
        }
    }
    for dy in 1..=4 {
        vol.set(rx, ry + height + dy, rz, VoxelKind::PineLeaf);
    }
}

/// 放置圆润花灌木丛
fn place_bush(vol: &mut VoxelVolume, rx: i32, ry: i32, rz: i32, r: f32, with_flowers: bool) {
    let ri = r.ceil() as i32;
    for dx in -ri..=ri {
        for dy in 0..=ri {
            for dz in -ri..=ri {
                let d = ((dx * dx + dz * dz) as f32 + (dy as f32 * 1.25).powi(2)).sqrt();
                if d <= r + (cell_hash(rx + dx, ry + dy, rz + dz) - 0.5) * 0.38 {
                    let k = if with_flowers && dy >= 1 && cell_hash(rx + dx, 55, rz + dz) > 0.87 {
                        VoxelKind::FlowerA
                    } else if dy >= 1 && cell_hash(rx + dx, dy, rz + dz) > 0.55 {
                        VoxelKind::LeafAlt
                    } else {
                        VoxelKind::LushGrass
                    };
                    vol.set_if_empty(rx + dx, ry + dy, rz + dz, k);
                }
            }
        }
    }
}

/// 构建全岛超密生态森林（巨型古树 + 6 棵高山松 + 5 棵四季花树 + 14 簇花灌木）
fn build_forest_voxels() -> VoxelVolume {
    let mut vol = VoxelVolume::new(-78, 78, -4, 78, -78, 78);

    // 1. 东侧标志性巨型四季古树
    let hy = sample_land_top_y(43, -4);
    place_grand_hero_tree(&mut vol, 43, hy, -4);

    // 2. 六棵错落高山针叶松（构成深邃远景天际线）
    for &(px, pz, h) in &[
        (-54_i32, -38_i32, 30_i32),
        (-22, -56, 32),
        (36, -44, 33),
        (56, 17, 27),
        (-58, 10, 25),
        (10, -56, 26),
    ] {
        let gy = sample_land_top_y(px, pz);
        place_tall_pine(&mut vol, px, gy, pz, h);
    }

    // 3. 五棵四季变色中号花树/枫树（避开凉亭、水车与木栈桥观景视野）
    for &(tx, tz, main_l, light_l, h) in &[
        (-44_i32, 12_i32, VoxelKind::LeafAlt, VoxelKind::LeafHeroLight, 16_i32),
        (48, 34, VoxelKind::LeafHero, VoxelKind::LeafHeroLight, 15),
        (-56, -4, VoxelKind::LeafAlt, VoxelKind::LeafHeroLight, 13),
        (44, -26, VoxelKind::LeafHero, VoxelKind::LeafHeroLight, 14),
        (-24, 48, VoxelKind::LeafAlt, VoxelKind::LeafHeroLight, 12),
    ] {
        let gy = sample_land_top_y(tx, tz);
        place_medium_tree(&mut vol, tx, gy, tz, main_l, light_l, h);
    }

    // 4. 园路、庭院、凉亭与溪岸低矮花灌木群
    for &(bx, bz, r, fl) in &[
        (-29_i32, 7_i32, 4.0_f32, true),
        (-25, 37, 3.6, false),
        (30, 42, 4.2, true),
        (27, -17, 3.8, true),
        (-10, -20, 3.3, false),
        (49, 26, 3.6, true),
        (-48, 42, 3.4, true),
        (-33, 41, 3.2, false),
        (39, -15, 3.4, true),
        (-36, -30, 3.5, false),
        (22, 30, 3.2, true),
        (-5, -44, 3.8, true),
        (14, 48, 3.3, true),
        (-40, 18, 3.1, false),
    ] {
        let gy = sample_land_top_y(bx, bz);
        place_bush(&mut vol, bx, gy + 1, bz, r, fl);
    }

    vol
}

/// 构建半木结构阿尔卑斯山丘木屋（约 36×46×30 体素：厚石基座、弧形石阶、雕花门廊雨棚、
/// 半木斜撑桁架外墙、十字窗格暖光窗+百叶+鲜花箱、双坡出挑红瓦顶、侧坡老虎窗、石砖高耸烟囱与储柴棚）
fn build_cottage_voxels() -> VoxelVolume {
    let mut vol = VoxelVolume::new(-24, 24, -4, 52, -20, 26);

    // 1. 粗砺鹅卵石与苔石基座（向下伸入地基 2 格避免浮空）
    for x in -17..=17 {
        for z in -13..=13 {
            for y in -2..=4 {
                let k = if y <= 0 || cell_hash(x, y, z) > 0.72 {
                    VoxelKind::DarkStone
                } else if cell_hash(x, y, z) > 0.46 {
                    VoxelKind::MossStone
                } else {
                    VoxelKind::Stone
                };
                vol.set(x, y, z, k);
            }
        }
    }

    // 2. 前门四阶弧形石阶 + 木质门廊宽地台
    for x in -7..=7 {
        for z in 14..=18 {
            for y in -2..=2 {
                vol.set(x, y, z, if y == 2 { VoxelKind::Plank } else if y == 1 { VoxelKind::Stone } else { VoxelKind::DarkStone });
            }
        }
    }
    for (half_w, z_pos, y_top) in [(6_i32, 19_i32, 1_i32), (5, 20, 0), (4, 21, -1)] {
        for x in -half_w..=half_w {
            for y in -2..=y_top {
                vol.set(x, y, z_pos, if y == y_top { VoxelKind::PathStone } else { VoxelKind::Stone });
            }
        }
    }

    // 3. 主体半木结构墙体（含真正斜向 X 形木桁架纹理，y = 5..=22, x ∈ [-15..=15], z ∈ [-11..=11]）
    for y in 5_i32..=22 {
        for x in -15_i32..=15 {
            for z in -11_i32..=11 {
                let on_x = x == -15 || x == 15;
                let on_z = z == -11 || z == 11;
                if !on_x && !on_z {
                    continue;
                }
                let upper = (14..=21).contains(&y);
                let brace_z = on_z && upper && ((x.abs() - (y - 13)).abs() == 7 || x.abs() + (y - 13) == 16);
                let brace_x = on_x && upper && (z.abs() - (y - 13)).abs() == 3;
                let is_timber = (on_x && on_z)
                    || y == 5
                    || y == 13
                    || y == 22
                    || (on_z && (x == -7 || x == 7))
                    || (on_x && (z == -4 || z == 4))
                    || brace_z
                    || brace_x;
                vol.set(x, y, z, if is_timber { VoxelKind::DarkWood } else { VoxelKind::Plaster });
            }
        }
    }

    // 4. 拱形厚橡木前门与黄铜门环（z = 11, x ∈ [-3..=3], y = 5..=15）
    for y in 5..=15 {
        for x in -3_i32..=3 {
            let arch_corner = (y == 15 && x.abs() >= 2) || (y == 14 && x.abs() == 3);
            if arch_corner || x.abs() == 3 || y == 15 {
                vol.set(x, y, 11, VoxelKind::DarkWood);
            } else {
                vol.set(x, y, 11, if x == 0 { VoxelKind::Wood } else { VoxelKind::Plank });
            }
        }
    }
    vol.set(1, 9, 12, VoxelKind::GoldTrim);
    vol.set(0, 16, 12, VoxelKind::DarkWood);
    vol.set(0, 16, 13, VoxelKind::GoldTrim);

    // 5. 前/左/右/后多格开窗洞（十字窗棂 + 突出窗台 + 两侧百叶窗 + 鲜花箱）
    for &wx0 in &[-13_i32, 9] {
        for x in wx0..=(wx0 + 4) {
            for y in 8..=12 {
                vol.clear(x, y, 11);
            }
            // 十字木窗棂（透出 4 格暖光）
            vol.set(wx0 + 2, 10, 11, VoxelKind::DarkWood);
            vol.set(x, 10, 11, VoxelKind::DarkWood);
            vol.set(wx0 + 2, 9, 11, VoxelKind::DarkWood);
            vol.set(wx0 + 2, 11, 11, VoxelKind::DarkWood);

            vol.set(x, 13, 12, VoxelKind::DarkWood);
            vol.set(x, 7, 12, VoxelKind::Wood);
            vol.set(x, 7, 13, VoxelKind::DarkWood);
            let fl = match (x - wx0) % 3 {
                1 => VoxelKind::FlowerA,
                2 => VoxelKind::FlowerB,
                _ => VoxelKind::LushGrass,
            };
            vol.set(x, 8, 12, fl);
        }
        for y in 8..=12 {
            vol.set(wx0 - 1, y, 12, VoxelKind::Wood);
            vol.set(wx0 + 5, y, 12, VoxelKind::Wood);
        }
    }
    // 左右侧墙双宽景窗 + 花箱
    for &sx in &[-15_i32, 15] {
        let out = if sx > 0 { 16 } else { -16 };
        for &wz0 in &[-8_i32, 3] {
            for z in wz0..=(wz0 + 4) {
                for y in 8..=12 {
                    vol.clear(sx, y, z);
                }
                vol.set(sx, 10, z, VoxelKind::DarkWood);
                vol.set(sx, 9, wz0 + 2, VoxelKind::DarkWood);
                vol.set(sx, 11, wz0 + 2, VoxelKind::DarkWood);
                vol.set(out, 7, z, VoxelKind::Wood);
                vol.set(out, 8, z, if z == wz0 + 2 { VoxelKind::FlowerB } else { VoxelKind::LushGrass });
            }
        }
    }
    // 后墙双窗
    for &wx0 in &[-11_i32, 6] {
        for x in wx0..=(wx0 + 4) {
            for y in 8..=12 {
                vol.clear(x, y, -11);
            }
            vol.set(x, 10, -11, VoxelKind::DarkWood);
            vol.set(wx0 + 2, 9, -11, VoxelKind::DarkWood);
            vol.set(wx0 + 2, 11, -11, VoxelKind::DarkWood);
        }
    }

    // 6. 门廊双立柱、斜撑托架与坡面瓦片雨棚
    for &px in &[-7_i32, 7] {
        for y in 3..=15 {
            vol.set(px, y, 18, VoxelKind::DarkWood);
        }
        // 门廊栏杆
        for z in 12..=17 {
            vol.set(px, 4, z, VoxelKind::Wood);
            if z % 2 == 0 {
                vol.set(px, 3, z, VoxelKind::DarkWood);
            }
        }
    }
    for x in -8_i32..=8 {
        vol.set(x, 15, 18, VoxelKind::RoofTrim);
        vol.set(x, 16, 17, VoxelKind::Roof);
        vol.set(x, 16, 18, VoxelKind::Roof);
        vol.set(x, 17, 15, VoxelKind::Roof);
        vol.set(x, 17, 16, VoxelKind::Roof);
        vol.set(x, 18, 13, VoxelKind::Roof);
        vol.set(x, 18, 14, VoxelKind::Roof);
        vol.set(x, 19, 12, VoxelKind::RoofTrim);
        if x.abs() == 8 {
            vol.set(x, 16, 17, VoxelKind::RoofTrim);
            vol.set(x, 17, 15, VoxelKind::RoofTrim);
            vol.set(x, 18, 13, VoxelKind::RoofTrim);
        }
    }

    // 7. 山墙三角形立面 + 陡峭出挑瓦片屋顶（y = 22..=40，四面出挑 3 格屋檐 + 雕饰屋脊）
    for step in 0_i32..=18 {
        let y = 22 + step;
        let half_x = 18 - step;
        if half_x >= 3 {
            for x in -(half_x - 3)..=(half_x - 3) {
                for &z in &[-11_i32, 11] {
                    let is_frame = x == 0 || y == 22 || y == 30 || x.abs() == (half_x - 3);
                    vol.set(x, y, z, if is_frame { VoxelKind::DarkWood } else { VoxelKind::Plaster });
                }
            }
        }
        for z in -14_i32..=14 {
            let is_eave = z.abs() >= 13;
            let k = if is_eave || step == 18 { VoxelKind::RoofTrim } else { VoxelKind::Roof };
            if half_x == 0 {
                vol.set(0, y, z, VoxelKind::RoofTrim);
                vol.set(0, y + 1, z, VoxelKind::DarkWood);
                if z.abs() == 14 {
                    vol.set(0, y + 2, z, VoxelKind::GoldTrim);
                }
            } else {
                vol.set(-half_x, y, z, k);
                vol.set(half_x, y, z, k);
                vol.set(-half_x + 1, y, z, if is_eave { VoxelKind::DarkWood } else { VoxelKind::Roof });
                vol.set(half_x - 1, y, z, if is_eave { VoxelKind::DarkWood } else { VoxelKind::Roof });
            }
        }
    }

    // 前后山墙阁楼圆拱暖窗（x ∈ [-2..=2], y = 27..=31, z = ±11）
    for &z in &[-11_i32, 11] {
        for x in -2..=2 {
            for y in 27..=31 {
                vol.clear(x, y, z);
            }
        }
        vol.set(0, 29, z, VoxelKind::DarkWood);
        for &ox in &[-3_i32, 3] {
            for y in 27..=30 {
                vol.set(ox, y, z, VoxelKind::DarkWood);
            }
        }
        for x in -2..=2 {
            vol.set(x, 32, z, VoxelKind::DarkWood);
            vol.set(x, 26, if z > 0 { z + 1 } else { z - 1 }, VoxelKind::Wood);
        }
    }

    // 左侧坡面精巧老虎窗（Dormer Window，x = -13..-8, z = -3..3, y = 25..31）
    for z in -3..=3 {
        for x in -14..=-8 {
            vol.set(x, 25, z, VoxelKind::DarkWood);
            if z.abs() == 3 {
                for y in 26..=29 {
                    vol.set(x, y, z, VoxelKind::Plaster);
                }
            }
        }
    }
    for step in 0..=3 {
        for x in -15..=-7 {
            vol.set(x, 29 + step, -(3 - step), VoxelKind::RoofTrim);
            vol.set(x, 29 + step, 3 - step, VoxelKind::RoofTrim);
        }
    }

    // 8. 高耸石砖混砌烟囱（x ∈ [8..=13], z ∈ [-10..=-5], y = 0..=45，顶口带叠涩石帽与防雨铁艺盖）
    for y in 0..=44 {
        for x in 8..=13 {
            for z in -10..=-5 {
                let inner = y >= 41 && (10..=11).contains(&x) && (-8..=-7).contains(&z);
                if inner {
                    vol.clear(x, y, z);
                } else {
                    let k = if y >= 43 {
                        VoxelKind::DarkStone
                    } else if (x + y * 2 + z) % 4 == 0 {
                        VoxelKind::Brick
                    } else if (x + y + z) % 3 == 0 {
                        VoxelKind::Stone
                    } else {
                        VoxelKind::Chimney
                    };
                    vol.set(x, y, z, k);
                }
            }
        }
    }
    for x in 7..=14 {
        for z in -11..=-4 {
            if x == 7 || x == 14 || z == -11 || z == -4 {
                vol.set(x, 44, z, VoxelKind::DarkStone);
            }
        }
    }

    // 9. 左侧墙外精致储柴棚与整齐柴堆
    for z in -7..=4 {
        for y in 2..=6 {
            vol.set(-16, y, z, if (y + z) % 2 == 0 { VoxelKind::Wood } else { VoxelKind::Plank });
            if y <= 5 {
                vol.set(-17, y, z, VoxelKind::DarkWood);
            }
            if y <= 3 {
                vol.set(-18, y, z, VoxelKind::Wood);
            }
        }
        vol.set(-16, 9, z, VoxelKind::Roof);
        vol.set(-17, 8, z, VoxelKind::Roof);
        vol.set(-18, 7, z, VoxelKind::RoofTrim);
        vol.set(-19, 6, z, VoxelKind::RoofTrim);
    }
    for &z in &[-7_i32, 4] {
        for y in 2..=6 {
            vol.set(-19, y, z, VoxelKind::DarkWood);
        }
    }

    vol
}

/// 构建超高精细八角收分石木风车塔 + 4 片大型双层格子木帆 + 塔顶可摆动鎏金风向标
fn build_windmill_voxels() -> (VoxelVolume, VoxelVolume, VoxelVolume) {
    let mut tower = VoxelVolume::new(-16, 16, -4, 68, -16, 16);

    // 1. 收分八角石砌基座 + 半木抹灰塔身（y = -2..=44，内部镂空便于中层亮窗）
    for y in -2..=44 {
        let t = (y.max(0) as f32 / 44.0).clamp(0.0, 1.0);
        let r = 12.2 - t * 4.2;
        let ri = r.ceil() as i32;
        for x in -ri..=ri {
            for z in -ri..=ri {
                let fx = x as f32;
                let fz = z as f32;
                let oct = (fx.abs().max(fz.abs()) * 0.85 + (fx.abs() + fz.abs()) * 0.42).max((fx * fx + fz * fz).sqrt() * 0.98);
                if oct > r {
                    continue;
                }
                let is_shell = oct >= r - 2.0 || y <= 2 || y >= 42;
                if !is_shell {
                    continue;
                }
                let kind = if y <= 18 {
                    if y <= 3 || (x + y + z) % 5 == 0 {
                        VoxelKind::DarkStone
                    } else if (x * 3 + y + z) % 6 == 0 {
                        VoxelKind::MossStone
                    } else if y == 18 {
                        VoxelKind::Brick
                    } else {
                        VoxelKind::Stone
                    }
                } else if y == 19 || y == 31 || y == 43 || x.abs() <= 1 || z.abs() <= 1 {
                    VoxelKind::DarkWood
                } else {
                    VoxelKind::Plaster
                };
                tower.set(x, y, z, kind);
            }
        }
    }

    // 2. 底部拱形重木门 + 石框 + 三级石台阶
    for y in 3..=12 {
        for x in -3_i32..=3 {
            for z in 9..=13 {
                if x.abs() <= 2 && y <= 10 {
                    tower.set(x, y, z, if z >= 12 { VoxelKind::DarkWood } else { VoxelKind::Wood });
                } else if z >= 11 && ((x.abs() == 3 && y <= 10) || (y == 11 && x.abs() <= 2) || (y == 12 && x.abs() <= 1)) {
                    tower.set(x, y, z, VoxelKind::DarkStone);
                }
            }
        }
    }
    for x in -4..=4 {
        tower.set(x, 0, 14, VoxelKind::Stone);
        tower.set(x, 1, 13, VoxelKind::PathStone);
        tower.set(x, 2, 12, VoxelKind::PathStone);
    }

    // 3. 悬挑环形木质观景露台、斜撑木托与雕花护栏（y = 26..=31）
    for x in -14..=14 {
        for z in -14..=14 {
            let d = ((x * x + z * z) as f32).sqrt();
            if (9.0..=13.2).contains(&d) {
                tower.set(x, 27, z, VoxelKind::Plank);
                if d <= 11.4 && (x.abs() <= 1 || z.abs() <= 1 || (x.abs() - z.abs()).abs() <= 1) {
                    tower.set(x, 26, z, VoxelKind::DarkWood);
                    tower.set(x, 25, z, VoxelKind::DarkWood);
                }
                if d >= 12.1 {
                    if (x + z) % 2 == 0 {
                        tower.set(x, 28, z, VoxelKind::DarkWood);
                        tower.set(x, 29, z, VoxelKind::DarkWood);
                    }
                    tower.set(x, 30, z, VoxelKind::Wood);
                }
            }
        }
    }

    // 4. 四面中层暖光小拱窗（y = 21..=24，彻底贯通八角石木塔壁直达内腔暖光芯）
    for &(wx, wz) in &[(0_i32, 10_i32), (0, -10), (10, 0), (-10, 0)] {
        for y in 21..=24 {
            for d in -1..=1 {
                for depth in 0..=4 {
                    if wx == 0 {
                        tower.clear(d, y, wz - wz.signum() * depth);
                    } else {
                        tower.clear(wx - wx.signum() * depth, y, d);
                    }
                }
            }
        }
    }

    // 5. 锥形瓦片穹顶 + 铜饰腰带（y = 44..=62）
    for step in 0..=17 {
        let y = 44 + step;
        let r = (10.8 - step as f32 * 0.60).max(0.6);
        let ri = r.ceil() as i32;
        for x in -ri..=ri {
            for z in -ri..=ri {
                let d = ((x * x + z * z) as f32).sqrt();
                if d <= r {
                    let k = if step == 0 || step == 17 {
                        VoxelKind::RoofTrim
                    } else if step == 1 || step == 16 {
                        VoxelKind::CopperRoof
                    } else {
                        VoxelKind::Roof
                    };
                    tower.set(x, y, z, k);
                }
            }
        }
    }
    for y in 62..=65 {
        tower.set(0, y, 0, VoxelKind::GoldTrim);
    }

    // 6. 4 片大型格子木帆（半径 27 格，带黄铜轮毂、双层主臂与格栅帆布）
    let mut blades = VoxelVolume::new(-29, 29, -29, 29, -8, 4);
    for x in -2_i32..=2 {
        for y in -2_i32..=2 {
            for z in -1_i32..=2 {
                let k = if z == 2 && x.abs() <= 1 && y.abs() <= 1 {
                    VoxelKind::GoldTrim
                } else {
                    VoxelKind::DarkWood
                };
                blades.set(x, y, z, k);
            }
        }
    }
    for z in -7_i32..=0 {
        for x in -1_i32..=1 {
            for y in -1_i32..=1 {
                if x.abs() + y.abs() <= 1 {
                    blades.set(x, y, z, VoxelKind::DarkWood);
                }
            }
        }
    }
    for k in 1..=27_i32 {
        blades.set(k, 0, 0, VoxelKind::DarkWood);
        blades.set(-k, 0, 0, VoxelKind::DarkWood);
        blades.set(0, k, 0, VoxelKind::DarkWood);
        blades.set(0, -k, 0, VoxelKind::DarkWood);
        if k <= 14 {
            blades.set(k, 0, -1, VoxelKind::Wood);
            blades.set(-k, 0, -1, VoxelKind::Wood);
            blades.set(0, k, -1, VoxelKind::Wood);
            blades.set(0, -k, -1, VoxelKind::Wood);
        }
        if k >= 6 {
            let is_rib = k == 6 || k == 11 || k == 16 || k == 21 || k == 27;
            for w in 1..=7 {
                let is_mid = w == 4;
                let kind = if is_rib || w == 7 || is_mid { VoxelKind::Wood } else { VoxelKind::Sail };
                let z_off = if w >= 5 && !is_rib && w != 7 { 1 } else { 0 };
                blades.set(k, w, z_off, kind);
                blades.set(-k, -w, z_off, kind);
                blades.set(-w, k, z_off, kind);
                blades.set(w, -k, z_off, kind);
            }
        }
    }

    // 7. 塔顶独立摇曳鎏金风向标
    let mut vane = VoxelVolume::new(-6, 6, 0, 8, -2, 2);
    for y in 0..=6 {
        vane.set(0, y, 0, VoxelKind::GoldTrim);
    }
    for x in -5..=5 {
        vane.set(x, 4, 0, VoxelKind::GoldTrim);
    }
    vane.set(4, 5, 0, VoxelKind::GoldTrim);
    vane.set(4, 3, 0, VoxelKind::GoldTrim);
    for x in -5..=-3 {
        vane.set(x, 5, 0, VoxelKind::FabricRed);
        vane.set(x, 3, 0, VoxelKind::FabricRed);
    }

    (tower, blades, vane)
}

/// ★ 新增：构建溪畔石木水车磨坊小屋 + 独立旋转 12 斗大水车轮
fn build_watermill_voxels() -> (VoxelVolume, VoxelVolume) {
    let mut house = VoxelVolume::new(-12, 16, -5, 24, -14, 10);

    // 湿润青苔石基座（东侧收齐在 x = 7，为大水车轮留足旋转净空）
    for x in -9..=7 {
        for z in -7..=7 {
            for y in -3..=2 {
                let k = if y <= 0 {
                    VoxelKind::DarkStone
                } else if (x + y + z) % 3 == 0 {
                    VoxelKind::MossStone
                } else {
                    VoxelKind::Stone
                };
                house.set(x, y, z, k);
            }
        }
    }
    // 磨坊半木石墙（东侧外墙 x = +7，水车轮中心在 x = +12.5）
    for y in 3..=12 {
        for x in -8..=7 {
            for z in -6..=6 {
                let on_x = x == -8 || x == 7;
                let on_z = z == -6 || z == 6;
                if !on_x && !on_z {
                    continue;
                }
                let k = if (on_x && on_z) || y == 3 || y == 12 {
                    VoxelKind::DarkWood
                } else if y <= 6 {
                    VoxelKind::Stone
                } else {
                    VoxelKind::Plaster
                };
                house.set(x, y, z, k);
            }
        }
    }
    // 前后暖光窗洞
    for &z in &[-6_i32, 6] {
        for x in -2..=2 {
            for y in 7..=10 {
                house.clear(x, y, z);
            }
            house.set(x, 6, z + z.signum(), VoxelKind::Wood);
        }
    }
    // 石板蓝灰瓦双坡屋顶（东檐收在 x = 8，与水车轮留足净空避免穿模）
    for step in 0..=8 {
        let y = 12 + step;
        let hz = 8 - step;
        for x in -10..=8 {
            let k = if x == -10 || x == 8 || step == 8 { VoxelKind::RoofTrim } else { VoxelKind::SlateRoof };
            if hz == 0 {
                house.set(x, y, 0, VoxelKind::RoofTrim);
                house.set(x, y + 1, 0, VoxelKind::DarkWood);
            } else {
                house.set(x, y, -hz, k);
                house.set(x, y, hz, k);
                house.set(x, y, -hz + 1, VoxelKind::SlateRoof);
                house.set(x, y, hz - 1, VoxelKind::SlateRoof);
            }
        }
        if hz >= 2 {
            for z in -(hz - 2)..=(hz - 2) {
                house.set(-8, y, z, VoxelKind::Plaster);
                house.set(7, y, z, VoxelKind::Plaster);
            }
        }
    }
    // 水车东侧高架木引水槽（槽底 x = 11..=14, y = 14；支撑柱退在 z = -12 与 -10，完全避开半径 8 格的水车轮）
    for z in -12..=-1 {
        for x in 11..=14 {
            house.set(x, 14, z, VoxelKind::WetWood);
        }
        house.set(11, 15, z, VoxelKind::DarkWood);
        house.set(14, 15, z, VoxelKind::DarkWood);
    }
    for &sz in &[-12_i32, -10] {
        for y in -2..=13 {
            house.set(11, y, sz, VoxelKind::WetWood);
            house.set(14, y, sz, VoxelKind::WetWood);
        }
    }

    // 独立大水车轮（绕 X 轴旋转，轴心在磨坊东侧 x = 12.5、y = 5.0，轮宽 [-2..=2] 落在 [10.5..=15.5]，与东墙保持 2.5 格清晰净空）
    let mut wheel = VoxelVolume::new(-6, 5, -10, 10, -10, 10);
    // 加长驱动轮轴（向左伸入磨坊东墙传动）与外侧黄铜轴套
    for x in -5_i32..=3 {
        for y in -1_i32..=1 {
            for z in -1_i32..=1 {
                if y.abs() + z.abs() <= 1 {
                    let k = if x == 3 { VoxelKind::GoldTrim } else { VoxelKind::DarkWood };
                    wheel.set(x, y, z, k);
                }
            }
        }
    }
    // 8 根辐射辐条
    for k in 1..=7_i32 {
        wheel.set(0, k, 0, VoxelKind::Wood);
        wheel.set(0, -k, 0, VoxelKind::Wood);
        wheel.set(0, 0, k, VoxelKind::Wood);
        wheel.set(0, 0, -k, VoxelKind::Wood);
        let d = (k as f32 * 0.707).round() as i32;
        if d <= 5 {
            wheel.set(0, d, d, VoxelKind::Wood);
            wheel.set(0, -d, d, VoxelKind::Wood);
            wheel.set(0, d, -d, VoxelKind::Wood);
            wheel.set(0, -d, -d, VoxelKind::Wood);
        }
    }
    // 双侧湿木圆轮辋 + 12 个横向盛水木斗
    for y in -8..=8 {
        for z in -8..=8 {
            let r = ((y * y + z * z) as f32).sqrt();
            if (6.0..=7.5).contains(&r) {
                wheel.set(-2, y, z, VoxelKind::WetWood);
                wheel.set(2, y, z, VoxelKind::WetWood);
            }
        }
    }
    for i in 0..12 {
        let ang = (i as f32 / 12.0) * TAU;
        for rad in [6.8_f32, 7.6, 8.2] {
            let py = (ang.sin() * rad).round() as i32;
            let pz = (ang.cos() * rad).round() as i32;
            for x in -2..=2 {
                wheel.set(x, py, pz, if rad > 7.9 { VoxelKind::Plank } else { VoxelKind::WetWood });
            }
        }
    }

    (house, wheel)
}

/// ★ 新增：构建西南崖边八角观景凉亭（石砌高台 + 八根朱漆木柱 + 镂空美人靠栏杆 + 双层翘角青铜石板攒尖顶 + 石桌石凳 + 独立摆动宫灯）
fn build_gazebo_voxels() -> (VoxelVolume, VoxelVolume) {
    let mut gazebo = VoxelVolume::new(-14, 14, -4, 34, -14, 14);

    // 1. 八角石砌高台（y = -3..=3）
    for y in -3_i32..=3 {
        let r: f32 = if y <= 1 { 10.4 } else { 9.6 };
        let ri = r.ceil() as i32;
        for x in -ri..=ri {
            for z in -ri..=ri {
                let fx = x.abs() as f32;
                let fz = z.abs() as f32;
                let oct = fx.max(fz).max((fx + fz) * 0.72);
                if oct <= r {
                    let k = if y == 3 {
                        if oct >= r - 1.2 { VoxelKind::Stone } else { VoxelKind::PathStone }
                    } else if (x + y + z) % 4 == 0 {
                        VoxelKind::MossStone
                    } else {
                        VoxelKind::Stone
                    };
                    gazebo.set(x, y, z, k);
                }
            }
        }
    }
    // 朝东北入口的石台阶
    for x in -2..=2 {
        gazebo.set(x, 2, -10, VoxelKind::PathStone);
        gazebo.set(x, 1, -11, VoxelKind::PathStone);
        gazebo.set(x, 0, -11, VoxelKind::Stone);
    }

    // 2. 八根朱红立柱（y = 4..=16）与镂空雕花围栏（入口处留空）
    let pillars: [(i32, i32); 8] = [
        (8, 3), (8, -3), (-8, 3), (-8, -3),
        (3, 8), (-3, 8), (3, -8), (-3, -8),
    ];
    for &(px, pz) in &pillars {
        gazebo.set(px, 4, pz, VoxelKind::Stone);
        for y in 5..=16 {
            gazebo.set(px, y, pz, VoxelKind::FabricRed);
        }
        gazebo.set(px, 16, pz, VoxelKind::GoldTrim);
    }
    // 环形护栏与顶部横枋
    for x in -9_i32..=9 {
        for z in -9_i32..=9 {
            let fx = x.abs() as f32;
            let fz = z.abs() as f32;
            let oct = fx.max(fz).max((fx + fz) * 0.72);
            if (7.6..=8.6).contains(&oct) {
                // 顶部横梁围合
                gazebo.set(x, 16, z, VoxelKind::DarkWood);
                // 低矮栏杆（北偏东入口留空）
                let is_entry = z <= -7 && x.abs() <= 2;
                if !is_entry {
                    gazebo.set(x, 4, z, VoxelKind::Wood);
                    if (x + z) % 2 == 0 {
                        gazebo.set(x, 5, z, VoxelKind::Wood);
                    }
                    gazebo.set(x, 6, z, VoxelKind::FabricRed);
                }
            }
        }
    }

    // 3. 亭内精致石圆桌与四张石凳
    for x in -2..=2 {
        for z in -2..=2 {
            if x * x + z * z <= 4 {
                gazebo.set(x, 6, z, VoxelKind::PathStone);
            }
        }
    }
    gazebo.set(0, 4, 0, VoxelKind::Stone);
    gazebo.set(0, 5, 0, VoxelKind::Stone);
    for &(sx, sz) in &[(4, 0), (-4, 0), (0, 4), (0, -4)] {
        gazebo.set(sx, 4, sz, VoxelKind::Stone);
        gazebo.set(sx, 5, sz, VoxelKind::PathStone);
    }

    // 4. 双层八角翘角青铜石板攒尖顶 + 鎏金宝顶（y = 17..=32）
    for step in 0..=11 {
        let y = 17 + step;
        let r = (12.2 - step as f32 * 0.96).max(0.8);
        let ri = r.ceil() as i32;
        for x in -ri..=ri {
            for z in -ri..=ri {
                let fx = x.abs() as f32;
                let fz = z.abs() as f32;
                let oct = fx.max(fz).max((fx + fz) * 0.72);
                if oct <= r && (oct >= r - 1.7 || step >= 9) {
                    let is_ridge = (fx - fz).abs() <= 0.8 || fx <= 0.6 || fz <= 0.6;
                    let k = if step == 0 {
                        VoxelKind::RoofTrim
                    } else if is_ridge {
                        VoxelKind::CopperRoof
                    } else {
                        VoxelKind::SlateRoof
                    };
                    gazebo.set(x, y, z, k);
                }
            }
        }
    }
    // 四向八角翘飞檐翼尖
    for &(ex, ez) in &[(12, 5), (12, -5), (-12, 5), (-12, -5), (5, 12), (-5, 12), (5, -12), (-5, -12)] {
        gazebo.set(ex, 18, ez, VoxelKind::GoldTrim);
    }
    for y in 29..=32 {
        gazebo.set(0, y, 0, VoxelKind::GoldTrim);
    }

    // 5. 亭顶悬垂暖金宫灯（独立摆动节点，锚点在悬挂顶绳 y = 0，向下垂挂至 y = -6）
    let mut lantern = VoxelVolume::new(-3, 3, -7, 1, -3, 3);
    lantern.set(0, 0, 0, VoxelKind::GoldTrim);
    lantern.set(0, -1, 0, VoxelKind::GoldTrim);
    for x in -1..=1 {
        for z in -1..=1 {
            lantern.set(x, -2, z, VoxelKind::FabricRed);
            lantern.set(x, -5, z, VoxelKind::FabricRed);
            for y in -4..=-3 {
                let k = if x.abs() == 1 && z.abs() == 1 { VoxelKind::GoldTrim } else { VoxelKind::LanternPaper };
                lantern.set(x, y, z, k);
            }
        }
    }
    lantern.set(0, -6, 0, VoxelKind::GoldTrim);

    (gazebo, lantern)
}

/// ★ 新增：构建绕岛巡航的高精细体素天空飞艇（红白条纹气囊、尾翼稳定舵、金属箍环、吊舱与高速旋转四叶黄铜螺旋桨）
fn build_airship_voxels() -> (VoxelVolume, VoxelVolume) {
    let mut body = VoxelVolume::new(-14, 14, -14, 16, -24, 24);

    // 1. 流线型纺锤红白条纹气囊（中心 y = +5，沿 Z 轴长 42 格）
    for z in -20_i32..=20 {
        let zn = z as f32 / 20.5;
        let profile = (1.0 - zn * zn).max(0.0).sqrt();
        let rad = profile * 8.6;
        let ri = rad.ceil() as i32;
        for x in -ri..=ri {
            for y in -ri..=ri {
                let r = ((x * x + y * y) as f32).sqrt();
                if r <= rad && r >= rad - 1.7 {
                    let ang = (y as f32).atan2(x as f32);
                    let stripe = ((ang * 6.0 / PI).floor() as i32).rem_euclid(2) == 0;
                    let is_band = z == -11 || z == 0 || z == 11;
                    let k = if is_band {
                        VoxelKind::GoldTrim
                    } else if stripe {
                        VoxelKind::FabricRed
                    } else {
                        VoxelKind::FabricCream
                    };
                    body.set(x, y + 5, z, k);
                }
            }
        }
    }
    // 艇首尖锥鎏金鼻帽
    for z in 20..=22 {
        body.set(0, 5, z, VoxelKind::GoldTrim);
    }

    // 2. 四向十字尾翼稳定舵（z ∈ [-21..=-13]）
    for z in -21..=-13 {
        let span = 2 + ((-12 - z) / 2).min(6);
        for d in 2..=span {
            let k = if z == -21 || d == span { VoxelKind::GoldTrim } else { VoxelKind::FabricRed };
            body.set(0, 5 + d, z, k);
            body.set(0, 5 - d, z, k);
            body.set(d, 5, z, k);
            body.set(-d, 5, z, k);
        }
    }

    // 3. 悬挂吊绳 + 精致木质船形吊舱（y ∈ [-10..=-4], z ∈ [-8..=9]）
    for &(rx, rz) in &[(-3, -6), (3, -6), (-3, 0), (3, 0), (-3, 6), (3, 6)] {
        for y in -5..=-1 {
            body.set(rx, y, rz, VoxelKind::Sail);
        }
    }
    for z in -8_i32..=9 {
        let half_w = if z.abs() >= 8 { 1 } else if z.abs() >= 6 { 2 } else { 3 };
        for x in -half_w..=half_w {
            body.set(x, -10, z, VoxelKind::DarkWood);
            if x.abs() == half_w || z.abs() >= 8 {
                body.set(x, -9, z, VoxelKind::Wood);
                body.set(x, -8, z, VoxelKind::Plank);
                // 船舱两侧透出暖光舷窗
                if z % 3 == 0 && z.abs() <= 6 && x.abs() == half_w {
                    body.set(x, -7, z, VoxelKind::LanternPaper);
                } else {
                    body.set(x, -7, z, VoxelKind::DarkWood);
                }
                body.set(x, -6, z, VoxelKind::GoldTrim);
            }
        }
    }
    // 艇首驾驶台护栏与小风帆旗
    body.set(0, -9, 10, VoxelKind::GoldTrim);
    body.set(0, -8, 10, VoxelKind::GoldTrim);

    // 4. 尾部高速旋转四叶黄铜螺旋桨（锚点在 (0, 0, 0)，挂在吊舱尾端 z = -10）
    let mut prop = VoxelVolume::new(-6, 6, -6, 6, -2, 2);
    prop.set(0, 0, 0, VoxelKind::GoldTrim);
    prop.set(0, 0, 1, VoxelKind::DarkWood);
    for k in 1..=5 {
        let kind = if k <= 2 { VoxelKind::GoldTrim } else { VoxelKind::Plank };
        prop.set(k, 0, 0, kind);
        prop.set(-k, 0, 0, kind);
        prop.set(0, k, 0, kind);
        prop.set(0, -k, 0, kind);
    }

    (body, prop)
}

/// 构建 17 格高雕花花园石灯笼（多层苔石基座 + 细柱 + 四柱镂空火盒 + 翘角攒尖顶 + 鎏金宝珠）
fn build_lantern_voxels() -> VoxelVolume {
    let mut vol = VoxelVolume::new(-5, 5, -1, 19, -5, 5);
    for x in -2_i32..=2 {
        for z in -2_i32..=2 {
            if x.abs() + z.abs() <= 3 {
                vol.set(x, 0, z, VoxelKind::MossStone);
                vol.set(x, 1, z, VoxelKind::Stone);
            }
        }
    }
    for x in -1..=1 {
        for z in -1..=1 {
            vol.set(x, 2, z, VoxelKind::DarkStone);
        }
    }
    for y in 3..=7 {
        vol.set(0, y, 0, VoxelKind::Stone);
    }
    for x in -2_i32..=2 {
        for z in -2_i32..=2 {
            if x.abs() + z.abs() <= 3 {
                vol.set(x, 8, z, VoxelKind::Stone);
            }
            if x.abs() == 1 && z.abs() == 1 {
                vol.set(x, 9, z, VoxelKind::DarkStone);
                vol.set(x, 10, z, VoxelKind::DarkStone);
                vol.set(x, 11, z, VoxelKind::DarkStone);
            }
        }
    }
    for x in -3_i32..=3 {
        for z in -3_i32..=3 {
            if x.abs() + z.abs() <= 5 {
                vol.set(x, 12, z, VoxelKind::MossStone);
            }
        }
    }
    for x in -2_i32..=2 {
        for z in -2_i32..=2 {
            if x.abs() + z.abs() <= 3 {
                vol.set(x, 13, z, VoxelKind::Stone);
            }
        }
    }
    for x in -1..=1 {
        for z in -1..=1 {
            vol.set(x, 14, z, VoxelKind::Stone);
        }
    }
    vol.set(0, 15, 0, VoxelKind::Stone);
    vol.set(0, 16, 0, VoxelKind::GoldTrim);
    vol
}

/// 构建悬空卫星副岛（层理浮岩倒锥、双色晶簇、细藤、鹅卵石小径 + 精致盆景树）
fn build_satellite_islet(radius: f32, leaf_main: VoxelKind, leaf_light: VoxelKind, is_pine: bool) -> VoxelVolume {
    let ri = radius.ceil() as i32 + 3;
    let mut vol = VoxelVolume::new(-ri - 6, ri + 6, -(ri * 3), 42, -ri - 6, ri + 6);
    for x in -ri..=ri {
        for z in -ri..=ri {
            let fx = x as f32;
            let fz = z as f32;
            let a = fz.atan2(fx);
            let contour = radius + (a * 3.0).sin() * 1.8 + (a * 5.0).cos() * 1.0;
            let d = (fx * fx + fz * fz).sqrt();
            if d > contour {
                continue;
            }
            let edge_t = (1.0 - d / contour).clamp(0.0, 1.0);
            let depth = (edge_t.powf(0.70) * radius * 2.15 + (fx * 0.25).sin() * (fz * 0.25).cos() * 2.8).round() as i32;
            let top_y = if edge_t > 0.55 { 3 } else if edge_t > 0.28 { 2 } else if edge_t > 0.12 { 1 } else { 0 };
            for y in -depth.max(3)..=top_y {
                let kind = if y == top_y {
                    if cell_hash(x, y, z) > 0.54 { VoxelKind::LushGrass } else { VoxelKind::Grass }
                } else if y >= top_y - 2 {
                    VoxelKind::Dirt
                } else if y <= -depth + 3 && edge_t > 0.44 && cell_hash(x / 2, y / 2, z / 2) > 0.72 {
                    if (x + z) % 3 == 0 { VoxelKind::CrystalWarm } else { VoxelKind::Crystal }
                } else if y < -depth / 2 {
                    VoxelKind::DarkStone
                } else if y > -5 && cell_hash(x, y, z) > 0.62 {
                    VoxelKind::MossStone
                } else {
                    VoxelKind::Stone
                };
                vol.set(x, y, z, kind);
            }
            if edge_t < 0.16 && cell_hash(x, 43, z) > 0.91 {
                let vlen = 4 + (cell_hash(x, 11, z) * 9.0) as i32;
                for dy in 1..=vlen {
                    vol.set(x, -depth - dy, z, VoxelKind::Vine);
                }
            }
            if edge_t > 0.30 && d > 5.0 && cell_hash(x, 151, z) > 0.96 {
                vol.set_if_empty(x, top_y + 1, z, VoxelKind::FlowerA);
            }
        }
    }
    if is_pine {
        place_tall_pine(&mut vol, 0, 3, 0, 22);
    } else {
        place_medium_tree(&mut vol, 0, 3, 0, leaf_main, leaf_light, 13);
    }
    vol
}

/// ★ 新增：构建第 4 座悬空副岛 —— 古代晶石圣坛（浮岩倒锥 + 环形石祭坛 + 四根古老符文残柱 + 独立悬浮晶核 + 反向旋转符文碎石环）
fn build_crystal_sanctuary_voxels() -> (VoxelVolume, VoxelVolume, VoxelVolume) {
    let radius = 15.0_f32;
    let ri = 18_i32;
    let mut island = VoxelVolume::new(-24, 24, -42, 26, -24, 24);
    for x in -ri..=ri {
        for z in -ri..=ri {
            let fx = x as f32;
            let fz = z as f32;
            let a = fz.atan2(fx);
            let contour = radius + (a * 4.0).cos() * 1.4 + (a * 3.0).sin() * 1.0;
            let d = (fx * fx + fz * fz).sqrt();
            if d > contour {
                continue;
            }
            let edge_t = (1.0 - d / contour).clamp(0.0, 1.0);
            let depth = (edge_t.powf(0.70) * radius * 2.1 + (fx * 0.28).sin() * (fz * 0.28).cos() * 2.4).round() as i32;
            let top_y = if d <= 8.5 { 4 } else if edge_t > 0.30 { 2 } else { 1 };
            for y in -depth.max(3)..=top_y {
                let kind = if y == top_y {
                    if d <= 8.5 {
                        if (x + z) % 3 == 0 { VoxelKind::Stone } else { VoxelKind::PathStone }
                    } else if cell_hash(x, y, z) > 0.5 {
                        VoxelKind::LushGrass
                    } else {
                        VoxelKind::Grass
                    }
                } else if y <= -depth + 3 && edge_t > 0.42 && cell_hash(x / 2, y / 2, z / 2) > 0.70 {
                    VoxelKind::Crystal
                } else if y < -depth / 2 {
                    VoxelKind::DarkStone
                } else if y > -4 && cell_hash(x, y, z) > 0.65 {
                    VoxelKind::MossStone
                } else {
                    VoxelKind::Stone
                };
                island.set(x, y, z, kind);
            }
        }
    }
    // 中心阶梯基台与四根古老符文石柱
    for x in -4..=4 {
        for z in -4..=4 {
            if x * x + z * z <= 16 {
                island.set(x, 5, z, VoxelKind::DarkStone);
            }
            if x * x + z * z <= 6 {
                island.set(x, 6, z, VoxelKind::GoldTrim);
            }
        }
    }
    for &(px, pz, h) in &[(7, 7, 15), (-7, 7, 13), (7, -7, 14), (-7, -7, 16)] {
        for dx in -1..=1 {
            for dz in -1..=1 {
                island.set(px + dx, 3, pz + dz, VoxelKind::DarkStone);
                island.set(px + dx, 4, pz + dz, VoxelKind::Stone);
                if dx.abs() + dz.abs() <= 1 {
                    for y in 5..=h {
                        let k = if y == h - 2 {
                            VoxelKind::Crystal
                        } else if y == h {
                            VoxelKind::GoldTrim
                        } else if x_hash_step(px, y, pz) {
                            VoxelKind::MossStone
                        } else {
                            VoxelKind::Stone
                        };
                        island.set(px + dx, y, pz + dz, k);
                    }
                }
            }
        }
    }

    // 独立悬浮自转八面体天空晶核（锚点居中）
    let mut core = VoxelVolume::new(-6, 6, -9, 9, -6, 6);
    for y in -7_i32..=7 {
        let r = (4 - (y.abs() * 4) / 7).max(0);
        for x in -r..=r {
            for z in -r..=r {
                if x.abs() + z.abs() <= r {
                    let k = if y.abs() <= 1 && x.abs() + z.abs() == r {
                        VoxelKind::GoldTrim
                    } else if (x + y + z) % 3 == 0 {
                        VoxelKind::CrystalWarm
                    } else {
                        VoxelKind::Crystal
                    };
                    core.set(x, y, z, k);
                }
            }
        }
    }

    // 独立反向旋转悬浮符文碎石环（半径 9~11 格，6 块带发光晶纹的浮石）
    let mut ring = VoxelVolume::new(-14, 14, -4, 4, -14, 14);
    for i in 0..6 {
        let ang = (i as f32 / 6.0) * TAU;
        let cx = (ang.cos() * 10.5).round() as i32;
        let cz = (ang.sin() * 10.5).round() as i32;
        for dx in -1_i32..=1 {
            for dy in -1_i32..=1 {
                for dz in -1_i32..=1 {
                    if dx.abs() + dy.abs() + dz.abs() <= 2 {
                        let k = if dy == 0 && (dx == 0 || dz == 0) {
                            VoxelKind::Crystal
                        } else {
                            VoxelKind::DarkStone
                        };
                        ring.set(cx + dx, dy, cz + dz, k);
                    }
                }
            }
        }
    }

    (island, core, ring)
}

#[inline]
fn x_hash_step(x: i32, y: i32, z: i32) -> bool {
    (x + y * 3 + z) % 4 == 0
}

/// 构建池塘水面、山泉跌水、水车落水帘与南崖垂落飞瀑网格（IOR `1.333` 折射）
fn build_water_mesh(water_cells: &[(i32, i32, i32)], cliff_lip_z: i32, voxel_size: f32) -> (MeshData, usize) {
    let mut vol = VoxelVolume::new(-80, 80, -78, 22, -80, 82);
    for &(x, y, z) in water_cells {
        vol.set(x, y, z, VoxelKind::Crystal);
    }
    // 沿悬崖唇沿 cliff_lip_z 倾泻而下的宽幅水帘（底部自然收束雾化）
    for y in -70..=0 {
        let z_front = if y >= -3 { cliff_lip_z + 1 } else { cliff_lip_z + 2 };
        for x in -1..=11 {
            if y < -40 && (x == -1 || x == 11) {
                continue;
            }
            if y < -54 && (x == 0 || x == 10) {
                continue;
            }
            if y < -62 && (x == 1 || x == 9) {
                continue;
            }
            vol.set(x, y, z_front, VoxelKind::Crystal);
            if y >= -30 {
                vol.set(x, y, z_front - 1, VoxelKind::Crystal);
            }
        }
    }
    // 上层山泉倾泻小跌水
    for y in 4..=10 {
        for x in -21..=-16 {
            vol.set(x, y, -36, VoxelKind::Crystal);
        }
    }
    // 水车磨坊木槽内水流与流向水车轮顶部的晶莹落水帘（槽内 x = -16..=-15, y = 19，于 z = -4 倾泻而下）
    for y in 2..=19 {
        for x in -16..=-15 {
            vol.set(x, y, -4, VoxelKind::Crystal);
        }
    }
    for z in -16..=-5 {
        for x in -16..=-15 {
            vol.set(x, 19, z, VoxelKind::Crystal);
        }
    }

    let water_voxel_count = vol.len();
    let sy_s = vol.stride_y as isize;
    let sz_s = vol.stride_z as isize;
    let cells = &vol.cells;
    let mut vertices = Vec::with_capacity(vol.len() * 4);
    let mut indices = Vec::with_capacity(vol.len() * 6);

    type WFace = ([i32; 3], [[f32; 3]; 4], isize);
    let faces: [WFace; 6] = [
        ([0, 1, 0], [[0.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]], sy_s),
        ([0, -1, 0], [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 1.0], [0.0, 0.0, 1.0]], -sy_s),
        ([1, 0, 0], [[1.0, 0.0, 1.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [1.0, 1.0, 1.0]], 1),
        ([-1, 0, 0], [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 1.0], [0.0, 1.0, 0.0]], -1),
        ([0, 0, 1], [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 1.0, 1.0]], sz_s),
        ([0, 0, -1], [[1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]], -sz_s),
    ];

    if vol.len() == 0 {
        return (MeshData::new(vertices, indices), 0);
    }
    for iz in vol.min_iz..=vol.max_iz {
        let z = vol.oz + iz as i32;
        let z_off = iz * vol.stride_z;
        for iy in vol.min_iy..=vol.max_iy {
            let y = vol.oy + iy as i32;
            let yz_off = z_off + iy * vol.stride_y;
            for ix in vol.min_ix..=vol.max_ix {
                let idx = yz_off + ix;
                if cells[idx] == 0 {
                    continue;
                }
                let x = vol.ox + ix as i32;
                let idx_i = idx as isize;
                // 仅上方无水体（水平池面）时略微下沉至 0.86，垂直瀑布水帘严密接满 1.0 消除横缝
                let top_h = if cells[(idx_i + sy_s) as usize] != 0 { 1.0 } else { 0.86 };
                for &(n, corners, step) in &faces {
                    if cells[(idx_i + step) as usize] != 0 {
                        continue;
                    }
                    let base = vertices.len() as u32;
                    let nf = [n[0] as f32, n[1] as f32, n[2] as f32];
                    for corner in corners {
                        let cy = if corner[1] > 0.5 { top_h } else { 0.0 };
                        vertices.push(Vertex3D {
                            position: [
                                (x as f32 + corner[0]) * voxel_size,
                                (y as f32 + cy) * voxel_size,
                                (z as f32 + corner[2]) * voxel_size,
                            ],
                            normal: nf,
                            tangent: [1.0, 0.0, 0.0, 1.0],
                            uv: [0.0, 0.0],
                            color: [1.0, 1.0, 1.0, 1.0],
                        });
                    }
                    indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
                }
            }
        }
    }
    (MeshData::new(vertices, indices), water_voxel_count)
}

/// 构建精细展翅体素飞鸟网格（实例化鸟群用）
fn build_bird_mesh() -> MeshData {
    let mut vol = VoxelVolume::new(-8, 8, -2, 4, -5, 7);
    for z in -4..=4 {
        vol.set(0, 0, z, VoxelKind::Plaster);
    }
    vol.set(0, 0, 5, VoxelKind::GoldTrim);
    vol.set(-1, 0, -4, VoxelKind::Sail);
    vol.set(1, 0, -4, VoxelKind::Sail);
    for w in 1..=7 {
        let lift = if w >= 5 { 1 } else { 0 };
        vol.set(w, lift, 0, VoxelKind::Sail);
        vol.set(-w, lift, 0, VoxelKind::Sail);
        if w <= 5 {
            vol.set(w, lift, 1, VoxelKind::Plaster);
            vol.set(-w, lift, 1, VoxelKind::Plaster);
        }
        if w <= 3 {
            vol.set(w, lift, -1, VoxelKind::Plaster);
            vol.set(-w, lift, -1, VoxelKind::Plaster);
        }
    }
    vol.to_mesh(Season::Spring, 0.032)
}

/// ★ 新增：构建分体式真实振翅大白鸟（躯干 + 左翼 + 右翼，绕翼根旋转实现生动扑扇动画）
fn build_flapping_bird_parts() -> (MeshData, MeshData, MeshData) {
    let mut body = VoxelVolume::new(-2, 2, -2, 3, -6, 8);
    for z in -5..=5 {
        body.set(0, 0, z, VoxelKind::Plaster);
        if (-2..=3).contains(&z) {
            body.set(0, 1, z, VoxelKind::Plaster);
        }
    }
    body.set(0, 1, 6, VoxelKind::GoldTrim);
    body.set(0, 1, 7, VoxelKind::GoldTrim);
    body.set(-1, 0, -5, VoxelKind::Sail);
    body.set(1, 0, -5, VoxelKind::Sail);

    let mut left_wing = VoxelVolume::new(-1, 10, -2, 3, -3, 3);
    let mut right_wing = VoxelVolume::new(-10, 1, -2, 3, -3, 3);
    for w in 1..=8 {
        let lift = if w >= 6 { 1 } else { 0 };
        let k = if w >= 7 { VoxelKind::DarkStone } else { VoxelKind::Sail };
        left_wing.set(w, lift, 0, k);
        right_wing.set(-w, lift, 0, k);
        if w <= 6 {
            left_wing.set(w, lift, 1, VoxelKind::Plaster);
            right_wing.set(-w, lift, 1, VoxelKind::Plaster);
        }
        if w <= 4 {
            left_wing.set(w, lift, -1, VoxelKind::Plaster);
            right_wing.set(-w, lift, -1, VoxelKind::Plaster);
        }
    }
    let scale = 0.038;
    (
        body.to_mesh(Season::Spring, scale),
        left_wing.to_mesh(Season::Spring, scale),
        right_wing.to_mesh(Season::Spring, scale),
    )
}

/// 构建池塘水下悠游的高精细红白锦鲤网格
fn build_koi_mesh() -> MeshData {
    let mut vol = VoxelVolume::new(-3, 3, -2, 2, -6, 6);
    for z in -5..=5 {
        let k = match z {
            5 | 2 | 1 | -2 => VoxelKind::FlowerA,
            _ => VoxelKind::Plaster,
        };
        vol.set(0, 0, z, k);
        if (-2..=3).contains(&z) {
            vol.set(0, 1, z, k);
        }
    }
    vol.set(1, 0, 2, VoxelKind::Plaster);
    vol.set(-1, 0, 2, VoxelKind::Plaster);
    vol.set(2, 0, 1, VoxelKind::FlowerA);
    vol.set(-2, 0, 1, VoxelKind::FlowerA);
    vol.set(1, 0, -5, VoxelKind::Plaster);
    vol.set(-1, 0, -5, VoxelKind::Plaster);
    vol.to_mesh(Season::Autumn, 0.032)
}

/// 构建超高分辨率蓬松立体积云网格
fn build_cloud_mesh() -> (MeshData, usize) {
    let mut vol = VoxelVolume::new(-18, 18, -2, 12, -12, 12);
    let puffs = [
        (0, 0, 0, 8.2_f32, 4.8_f32),
        (-7, 0, 0, 6.0, 3.6),
        (7, 0, 1, 6.4, 3.8),
        (3, 3, 0, 5.4, 3.8),
        (-3, 2, -3, 5.2, 3.4),
        (0, 1, 4, 4.6, 3.0),
    ];
    for (cx, cy, cz, rx, ry) in puffs {
        let rxi = rx.ceil() as i32;
        let ryi = ry.ceil() as i32;
        for dx in -rxi..=rxi {
            for dy in 0..=ryi {
                for dz in -rxi..=rxi {
                    let d = ((dx * dx + dz * dz) as f32 / (rx * rx) + (dy as f32 / ry).powi(2)).sqrt();
                    if d <= 1.0 {
                        vol.set_if_empty(cx + dx, cy + dy, cz + dz, VoxelKind::SnowCap);
                    }
                }
            }
        }
    }
    let cnt = vol.len();
    (vol.to_mesh(Season::Winter, 0.105), cnt)
}

struct IslandWorld {
    scene: Scene3D,
    player: AnimationPlayer,
    particles: ParticleSystem3D,
    season_emitter: EmitterId,
    mist_emitter: EmitterId,
    wheel_splash_emitter: EmitterId,
    smoke_emitter: EmitterId,
    crystal_emitter: EmitterId,
    terrain_vol: VoxelVolume,
    terrain_mesh: MeshId,
    forest_vol: VoxelVolume,
    forest_mesh: MeshId,
    bridge_vol: VoxelVolume,
    bridge_mesh: MeshId,
    cottage_vol: VoxelVolume,
    cottage_mesh: MeshId,
    windmill_tower_vol: VoxelVolume,
    windmill_tower_mesh: MeshId,
    watermill_vol: VoxelVolume,
    watermill_mesh: MeshId,
    gazebo_vol: VoxelVolume,
    gazebo_mesh: MeshId,
    islet_a_vol: VoxelVolume,
    islet_a_mesh: MeshId,
    islet_b_vol: VoxelVolume,
    islet_b_mesh: MeshId,
    islet_c_vol: VoxelVolume,
    islet_c_mesh: MeshId,
    sanctuary_vol: VoxelVolume,
    sanctuary_mesh: MeshId,
    water_mat: MaterialId,
    window_glow_mat: MaterialId,
    lantern_glow_mat: MaterialId,
    crystal_glow_mat: MaterialId,
    season_particle_mat: MaterialId,
    cloud_mat: MaterialId,
    cottage_node: NodeId,
    windmill_node: NodeId,
    watermill_node: NodeId,
    gazebo_node: NodeId,
    airship_node: NodeId,
    sanctuary_node: NodeId,
    tree_anchor_pos: Vec3,
    waterfall_anchor_pos: Vec3,
    total_voxels: usize,
}

fn build_island_world(initial_season: Season, initial_particles: usize) -> IslandWorld {
    let scene = Scene3D::new();
    scene.set_grid(|g| {
        g.visible = false;
        g.shadow_catcher = false;
    });

    let voxel_mat = scene.add_material3d(Material3D::standard(Color::WHITE).with_metallic(0.03).with_roughness(0.84));
    let foliage_mat = scene.add_material3d(Material3D::standard(Color::WHITE).with_metallic(0.0).with_roughness(0.76));
    let water_mat = scene.add_material3d(Material3D::glass(Color::hex(0x3ad6f2), 0.04, 1.333));
    let window_glow_mat = scene.add_material3d(Material3D::emissive(Color::hex(0xffbe55), 3.4));
    let lantern_glow_mat = scene.add_material3d(Material3D::emissive(Color::hex(0xffa438), 4.2));
    let crystal_glow_mat = scene.add_material3d(Material3D::emissive(Color::hex(0x52e8ff), 3.6));
    let cloud_mat = scene.add_material3d(Material3D::standard(Color::hex(0xffffff)).with_roughness(0.92));

    // 1. 主浮空岛地形（约 60万+ 体素）
    let (terrain_vol, water_cells, cliff_lip_z) = build_main_island_terrain();
    let terrain_mesh = scene.add_mesh(terrain_vol.to_mesh(initial_season, VOXEL));
    scene.add_mesh_node("主浮空岛", terrain_mesh, voxel_mat, Transform3D::IDENTITY);

    // 2. 四季生态森林
    let forest_vol = build_forest_voxels();
    let forest_mesh = scene.add_mesh(forest_vol.to_mesh(initial_season, VOXEL));
    scene.add_mesh_node("四季生态林", forest_mesh, foliage_mat, Transform3D::IDENTITY);

    // 3. 翡翠石拱木桥 + 临水木栈桥 + 随波摇曳双桨小木船
    let bridge_vol = build_bridge_voxels();
    let bridge_mesh = scene.add_mesh(bridge_vol.to_mesh(initial_season, VOXEL));
    scene.add_mesh_node("翡翠石拱桥", bridge_mesh, voxel_mat, Transform3D::IDENTITY);

    let pier_vol = build_pier_voxels();
    let pier_mesh = scene.add_mesh(pier_vol.to_mesh(initial_season, VOXEL));
    scene.add_mesh_node("湖畔木栈桥", pier_mesh, voxel_mat, Transform3D::IDENTITY);

    let boat_vol = build_rowboat_voxels();
    let boat_mesh = scene.add_mesh(boat_vol.to_mesh(initial_season, VOXEL * 0.92));
    let boat_origin = Vec3::new(21.0 * VOXEL, 0.40 * VOXEL, 26.2 * VOXEL);
    let boat_node = scene.add_mesh_node(
        "湖畔小木船",
        boat_mesh,
        voxel_mat,
        Transform3D::from_translation(boat_origin).with_euler_yxz(0.28, 0.0, 0.0),
    );

    // 4. 物理折射池塘、溪流、水车落水帘与南崖飞瀑
    let (water_mesh_data, water_voxel_count) = build_water_mesh(&water_cells, cliff_lip_z, VOXEL);
    let water_mesh = scene.add_mesh(water_mesh_data);
    let water_node = scene.add_mesh_node("翡翠瀑布与池塘", water_mesh, water_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(water_node, false);

    // 5. 半木结构阿尔卑斯木屋（中北向阳梯田 (+7, 14, -27)）
    let cottage_vol = build_cottage_voxels();
    let cottage_mesh = scene.add_mesh(cottage_vol.to_mesh(initial_season, VOXEL));
    let cottage_origin = Vec3::new(7.0 * VOXEL, 14.0 * VOXEL, -27.0 * VOXEL);
    let cottage_yaw = 0.12_f32;
    let cottage_node = scene.add_mesh_node(
        "山丘木屋",
        cottage_mesh,
        voxel_mat,
        Transform3D::from_translation(cottage_origin).with_euler_yxz(cottage_yaw, 0.0, 0.0),
    );
    let win_mesh = scene.add_mesh(MeshData::box_mesh(28.0 * VOXEL, 10.5 * VOXEL, 20.4 * VOXEL));
    let win_node = scene.add_mesh_node(
        "木屋暖光窗芯",
        win_mesh,
        window_glow_mat,
        Transform3D::from_xyz(0.5 * VOXEL, 11.2 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(win_node, Some(cottage_node));
    scene.set_cast_shadows(win_node, false);

    let attic_win_mesh = scene.add_mesh(MeshData::box_mesh(5.2 * VOXEL, 5.4 * VOXEL, 20.4 * VOXEL));
    let attic_win_node = scene.add_mesh_node(
        "阁楼暖光窗",
        attic_win_mesh,
        window_glow_mat,
        Transform3D::from_xyz(0.5 * VOXEL, 29.5 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(attic_win_node, Some(cottage_node));
    scene.set_cast_shadows(attic_win_node, false);

    // 6. 八角收分石木风车塔 + 旋转木帆 + 摇曳鎏金风向标（西北石丘 (-46, 19, -17)）
    let (windmill_tower_vol, windmill_blades_vol, windmill_vane_vol) = build_windmill_voxels();
    let windmill_tower_mesh = scene.add_mesh(windmill_tower_vol.to_mesh(initial_season, VOXEL));
    let windmill_blades_mesh = scene.add_mesh(windmill_blades_vol.to_mesh(initial_season, VOXEL));
    let windmill_vane_mesh = scene.add_mesh(windmill_vane_vol.to_mesh(initial_season, VOXEL));
    let windmill_node = scene.add_mesh_node(
        "生态风车",
        windmill_tower_mesh,
        voxel_mat,
        Transform3D::from_xyz(-46.0 * VOXEL, 19.0 * VOXEL, -17.0 * VOXEL).with_euler_yxz(0.42, 0.0, 0.0),
    );
    let blades_node = scene.add_mesh_node(
        "风车木帆",
        windmill_blades_mesh,
        voxel_mat,
        Transform3D::from_xyz(0.5 * VOXEL, 39.0 * VOXEL, 14.0 * VOXEL),
    );
    scene.set_parent(blades_node, Some(windmill_node));

    let vane_node = scene.add_mesh_node(
        "风车鎏金风向标",
        windmill_vane_mesh,
        voxel_mat,
        Transform3D::from_xyz(0.5 * VOXEL, 65.0 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(vane_node, Some(windmill_node));

    // 内缩在八角风车塔壁内部（半宽 5.3 < 斜角塔内径 5.8），仅透过四面中层小拱窗透光，不穿出塔墙
    let mill_win_mesh = scene.add_mesh(MeshData::box_mesh(10.6 * VOXEL, 4.0 * VOXEL, 10.6 * VOXEL));
    let mill_win_node = scene.add_mesh_node(
        "风车灯窗",
        mill_win_mesh,
        window_glow_mat,
        Transform3D::from_xyz(0.5 * VOXEL, 23.0 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(mill_win_node, Some(windmill_node));
    scene.set_cast_shadows(mill_win_node, false);

    // 7. ★ 新增：溪畔水车磨坊与旋转大水车轮（溪谷西岸 (-28, 4, -4)，水车轮居中悬于溪流正中且与左房留足净空）
    let (watermill_vol, waterwheel_vol) = build_watermill_voxels();
    let watermill_mesh = scene.add_mesh(watermill_vol.to_mesh(initial_season, VOXEL));
    let waterwheel_mesh = scene.add_mesh(waterwheel_vol.to_mesh(initial_season, VOXEL));
    let watermill_origin = Vec3::new(-28.0 * VOXEL, 4.0 * VOXEL, -4.0 * VOXEL);
    let watermill_node = scene.add_mesh_node(
        "溪畔水车磨坊",
        watermill_mesh,
        voxel_mat,
        Transform3D::from_translation(watermill_origin),
    );
    let waterwheel_node = scene.add_mesh_node(
        "大水车轮",
        waterwheel_mesh,
        voxel_mat,
        Transform3D::from_xyz(12.5 * VOXEL, 5.0 * VOXEL, 0.0),
    );
    scene.set_parent(waterwheel_node, Some(watermill_node));

    let wm_win_mesh = scene.add_mesh(MeshData::box_mesh(11.0 * VOXEL, 4.0 * VOXEL, 10.0 * VOXEL));
    let wm_win_node = scene.add_mesh_node(
        "磨坊暖光窗",
        wm_win_mesh,
        window_glow_mat,
        Transform3D::from_xyz(-0.5 * VOXEL, 8.8 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(wm_win_node, Some(watermill_node));
    scene.set_cast_shadows(wm_win_node, false);

    // 8. ★ 新增：西南崖边八角观景凉亭与轻摆宫灯（西南观景台 (-42, 7, 32)）
    let (gazebo_vol, gazebo_lantern_vol) = build_gazebo_voxels();
    let gazebo_mesh = scene.add_mesh(gazebo_vol.to_mesh(initial_season, VOXEL));
    let gazebo_lantern_mesh = scene.add_mesh(gazebo_lantern_vol.to_mesh(initial_season, VOXEL));
    let gazebo_origin = Vec3::new(-42.0 * VOXEL, 7.0 * VOXEL, 32.0 * VOXEL);
    let gazebo_node = scene.add_mesh_node(
        "观景凉亭",
        gazebo_mesh,
        voxel_mat,
        Transform3D::from_translation(gazebo_origin).with_euler_yxz(0.55, 0.0, 0.0),
    );
    let gazebo_lantern_node = scene.add_mesh_node(
        "凉亭宫灯",
        gazebo_lantern_mesh,
        voxel_mat,
        Transform3D::from_xyz(0.5 * VOXEL, 16.5 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(gazebo_lantern_node, Some(gazebo_node));

    let gz_glow_mesh = scene.add_mesh(MeshData::cube(VOXEL * 2.1));
    let gz_glow_node = scene.add_mesh_node(
        "凉亭宫灯芯",
        gz_glow_mesh,
        lantern_glow_mat,
        Transform3D::from_xyz(0.5 * VOXEL, -3.5 * VOXEL, 0.5 * VOXEL),
    );
    scene.set_parent(gz_glow_node, Some(gazebo_lantern_node));
    scene.set_cast_shadows(gz_glow_node, false);

    // 9. 八座雕花花园石灯笼（自动贴合高程 + 暖金 HDR 灯芯）
    let lantern_vol = build_lantern_voxels();
    let lantern_mesh = scene.add_mesh(lantern_vol.to_mesh(initial_season, VOXEL * 0.80));
    let lantern_core_mesh = scene.add_mesh(MeshData::cube(VOXEL * 1.45));
    let lantern_spots: [(&str, i32, i32); 8] = [
        ("石桥西灯", -19, 43),
        ("石桥东灯", 29, 43),
        ("屋前石灯", -6, -8),
        ("栈桥石灯", 35, 17),
        ("风车石灯", -34, -4),
        ("凉亭石灯", -31, 23),
        ("水车石灯", -22, 5),
        ("菜园石灯", 23, -19),
    ];
    for (name, lx, lz) in lantern_spots {
        let ly = sample_land_top_y(lx, lz);
        let pos = Vec3::new(lx as f32 * VOXEL, (ly as f32 + 0.6) * VOXEL, lz as f32 * VOXEL);
        let ln = scene.add_mesh_node(name, lantern_mesh, voxel_mat, Transform3D::from_translation(pos));
        let core = scene.add_mesh_node(
            format!("{name}·灯芯"),
            lantern_core_mesh,
            lantern_glow_mat,
            Transform3D::from_xyz(0.40 * VOXEL, 8.2 * VOXEL, 0.40 * VOXEL),
        );
        scene.set_parent(core, Some(ln));
        scene.set_cast_shadows(core, false);
    }

    // 10. 四座高低错落的高精度卫星浮岛（东/西/北 + ★ 新增晶石圣坛副岛）
    let islet_a_vol = build_satellite_islet(18.0, VoxelKind::LeafHero, VoxelKind::LeafHeroLight, false);
    let islet_a_mesh = scene.add_mesh(islet_a_vol.to_mesh(initial_season, VOXEL * 0.92));
    let islet_a = scene.add_mesh_node("浮空副岛·东", islet_a_mesh, voxel_mat, Transform3D::from_xyz(7.3, 0.9, -1.6));

    let islet_b_vol = build_satellite_islet(15.8, VoxelKind::PineLeaf, VoxelKind::PineLeaf, true);
    let islet_b_mesh = scene.add_mesh(islet_b_vol.to_mesh(initial_season, VOXEL * 0.92));
    let islet_b = scene.add_mesh_node("浮空副岛·西", islet_b_mesh, voxel_mat, Transform3D::from_xyz(-7.1, -1.1, 3.9));

    let islet_c_vol = build_satellite_islet(13.8, VoxelKind::LeafAlt, VoxelKind::LeafHeroLight, false);
    let islet_c_mesh = scene.add_mesh(islet_c_vol.to_mesh(initial_season, VOXEL * 0.90));
    let islet_c = scene.add_mesh_node("浮空副岛·北", islet_c_mesh, voxel_mat, Transform3D::from_xyz(5.5, 3.4, -7.9));

    let (sanctuary_vol, crystal_core_vol, crystal_ring_vol) = build_crystal_sanctuary_voxels();
    let sanctuary_mesh = scene.add_mesh(sanctuary_vol.to_mesh(initial_season, VOXEL * 0.92));
    let crystal_core_mesh = scene.add_mesh(crystal_core_vol.to_mesh(initial_season, VOXEL * 0.95));
    let crystal_ring_mesh = scene.add_mesh(crystal_ring_vol.to_mesh(initial_season, VOXEL * 0.92));
    let sanctuary_pos = Vec3::new(-5.8, 3.2, -6.8);
    let sanctuary_node = scene.add_mesh_node("浮空副岛·晶石圣坛", sanctuary_mesh, voxel_mat, Transform3D::from_translation(sanctuary_pos));
    let crystal_core_node = scene.add_mesh_node(
        "圣坛天空晶核",
        crystal_core_mesh,
        crystal_glow_mat,
        Transform3D::from_xyz(0.0, 15.0 * VOXEL, 0.0),
    );
    scene.set_parent(crystal_core_node, Some(sanctuary_node));
    scene.set_cast_shadows(crystal_core_node, false);

    let crystal_ring_node = scene.add_mesh_node(
        "圣坛符文石环",
        crystal_ring_mesh,
        voxel_mat,
        Transform3D::from_xyz(0.0, 15.0 * VOXEL, 0.0).with_euler_yxz(0.0, 0.28, 0.14),
    );
    scene.set_parent(crystal_ring_node, Some(sanctuary_node));

    // 11. ★ 新增：绕岛巡航的高精细天空飞艇（挂在轨道节点上，机身波浪起伏 + 尾部螺旋桨高速自转）
    let (airship_body_vol, airship_prop_vol) = build_airship_voxels();
    let airship_body_mesh = scene.add_mesh(airship_body_vol.to_mesh(initial_season, VOXEL * 0.85));
    let airship_prop_mesh = scene.add_mesh(airship_prop_vol.to_mesh(initial_season, VOXEL * 0.85));
    let airship_orbit = scene.add_group_node("飞艇巡航轨道", Transform3D::from_xyz(0.0, 5.2, 0.0));
    let airship_node = scene.add_mesh_node(
        "天空飞艇",
        airship_body_mesh,
        voxel_mat,
        Transform3D::from_xyz(7.6, 0.0, 0.0),
    );
    scene.set_parent(airship_node, Some(airship_orbit));

    let airship_prop_node = scene.add_mesh_node(
        "飞艇螺旋桨",
        airship_prop_mesh,
        voxel_mat,
        Transform3D::from_xyz(0.0, -7.8 * VOXEL * 0.85, -10.2 * VOXEL * 0.85),
    );
    scene.set_parent(airship_prop_node, Some(airship_node));

    let cabin_glow_mesh = scene.add_mesh(MeshData::box_mesh(4.8 * VOXEL * 0.85, 2.2 * VOXEL * 0.85, 11.0 * VOXEL * 0.85));
    let cabin_glow_node = scene.add_mesh_node(
        "飞艇舱灯",
        cabin_glow_mesh,
        window_glow_mat,
        Transform3D::from_xyz(0.0, -7.4 * VOXEL * 0.85, 0.5 * VOXEL * 0.85),
    );
    scene.set_parent(cabin_glow_node, Some(airship_node));
    scene.set_cast_shadows(cabin_glow_node, false);

    // 12. 双层视差立体积云群（高空层与低空层不同步绕行）
    let (cloud_mesh_data, cloud_voxels) = build_cloud_mesh();
    let cloud_mesh = scene.add_mesh(cloud_mesh_data);
    let cloud_orbit_high = scene.add_group_node("高空流云轨道", Transform3D::IDENTITY);
    let clouds_high = scene.add_mesh_node("高空体素白云", cloud_mesh, cloud_mat, Transform3D::IDENTITY);
    scene.set_parent(clouds_high, Some(cloud_orbit_high));
    scene.set_cast_shadows(clouds_high, false);
    scene.set_instances(
        clouds_high,
        vec![
            InstanceData::new(Transform3D::from_xyz(-9.8, 6.2, -7.8).with_scale(Vec3::splat(1.08))),
            InstanceData::new(Transform3D::from_xyz(10.2, 5.4, -5.0).with_scale(Vec3::splat(0.95))),
            InstanceData::new(Transform3D::from_xyz(1.8, 7.6, -11.2).with_scale(Vec3::splat(1.22))),
            InstanceData::new(Transform3D::from_xyz(-5.4, 6.8, 9.6).with_scale(Vec3::splat(0.96))),
        ],
    );

    let cloud_orbit_low = scene.add_group_node("低空浮云轨道", Transform3D::IDENTITY);
    let clouds_low = scene.add_mesh_node("低空浮云群", cloud_mesh, cloud_mat, Transform3D::IDENTITY);
    scene.set_parent(clouds_low, Some(cloud_orbit_low));
    scene.set_cast_shadows(clouds_low, false);
    scene.set_instances(
        clouds_low,
        vec![
            InstanceData::new(Transform3D::from_xyz(-8.0, -3.6, 8.8).with_scale(Vec3::splat(0.86))),
            InstanceData::new(Transform3D::from_xyz(8.8, -3.0, 7.2).with_scale(Vec3::splat(0.92))),
            InstanceData::new(Transform3D::from_xyz(0.6, -4.4, -9.2).with_scale(Vec3::splat(0.80))),
        ],
    );

    // 13. 两群分层盘旋飞鸟 + ★ 2 只真实振翅领航大白鸟
    let bird_mesh = scene.add_mesh(build_bird_mesh());
    let bird_orbit_high = scene.add_group_node("高空飞鸟轨道", Transform3D::from_xyz(0.0, 4.9, 0.0));
    let bird_node_high = scene.add_mesh_node("高空飞鸟群", bird_mesh, voxel_mat, Transform3D::IDENTITY);
    scene.set_parent(bird_node_high, Some(bird_orbit_high));
    scene.set_instances(
        bird_node_high,
        vec![
            InstanceData::new(Transform3D::from_xyz(5.1, 0.35, 0.0).with_euler_yxz(0.0, 0.0, -0.15)),
            InstanceData::new(Transform3D::from_xyz(4.6, 0.65, -0.82).with_euler_yxz(0.12, 0.0, -0.18)),
            InstanceData::new(Transform3D::from_xyz(5.6, 0.16, -0.70).with_euler_yxz(-0.08, 0.0, -0.12)),
            InstanceData::new(Transform3D::from_xyz(-5.2, 0.90, 1.35).with_euler_yxz(PI, 0.0, 0.14)),
            InstanceData::new(Transform3D::from_xyz(-4.7, 1.15, 1.95).with_euler_yxz(PI + 0.1, 0.0, 0.10)),
            InstanceData::new(Transform3D::from_xyz(-5.6, 0.72, 1.80).with_euler_yxz(PI - 0.06, 0.0, 0.16)),
        ],
    );

    let (fb_body_data, fb_lw_data, fb_rw_data) = build_flapping_bird_parts();
    let fb_body_mesh = scene.add_mesh(fb_body_data);
    let fb_lw_mesh = scene.add_mesh(fb_lw_data);
    let fb_rw_mesh = scene.add_mesh(fb_rw_data);
    let bird_orbit_flap = scene.add_group_node("振翅领航鸟轨道", Transform3D::from_xyz(0.0, 3.6, 0.0));

    let lead_bird_a = scene.add_mesh_node(
        "振翅白鸟·甲",
        fb_body_mesh,
        voxel_mat,
        Transform3D::from_xyz(4.3, 0.2, 0.0).with_euler_yxz(PI, 0.0, 0.12),
    );
    scene.set_parent(lead_bird_a, Some(bird_orbit_flap));
    let lead_a_lw = scene.add_mesh_node("白鸟甲左翼", fb_lw_mesh, voxel_mat, Transform3D::IDENTITY);
    let lead_a_rw = scene.add_mesh_node("白鸟甲右翼", fb_rw_mesh, voxel_mat, Transform3D::IDENTITY);
    scene.set_parent(lead_a_lw, Some(lead_bird_a));
    scene.set_parent(lead_a_rw, Some(lead_bird_a));

    let lead_bird_b = scene.add_mesh_node(
        "振翅白鸟·乙",
        fb_body_mesh,
        voxel_mat,
        Transform3D::from_xyz(-4.1, 0.6, 0.6).with_euler_yxz(0.0, 0.0, -0.10),
    );
    scene.set_parent(lead_bird_b, Some(bird_orbit_flap));
    let lead_b_lw = scene.add_mesh_node("白鸟乙左翼", fb_lw_mesh, voxel_mat, Transform3D::IDENTITY);
    let lead_b_rw = scene.add_mesh_node("白鸟乙右翼", fb_rw_mesh, voxel_mat, Transform3D::IDENTITY);
    scene.set_parent(lead_b_lw, Some(lead_bird_b));
    scene.set_parent(lead_b_rw, Some(lead_bird_b));

    // 14. 池塘水下双层交错游动的红白锦鲤群
    let koi_mesh = scene.add_mesh(build_koi_mesh());
    let koi_center = Vec3::new(5.0 * VOXEL, -1.6 * VOXEL, 20.0 * VOXEL);
    let koi_orbit_outer = scene.add_group_node("池塘外圈锦鲤", Transform3D::from_translation(koi_center));
    let koi_outer_node = scene.add_mesh_node("外圈锦鲤", koi_mesh, foliage_mat, Transform3D::IDENTITY);
    scene.set_parent(koi_outer_node, Some(koi_orbit_outer));
    scene.set_cast_shadows(koi_outer_node, false);
    scene.set_instances(
        koi_outer_node,
        vec![
            InstanceData::new(Transform3D::from_xyz(0.70, 0.0, 0.0)),
            InstanceData::new(Transform3D::from_xyz(-0.66, 0.02, 0.22).with_euler_yxz(PI, 0.0, 0.0)),
            InstanceData::new(Transform3D::from_xyz(0.18, -0.02, -0.64).with_euler_yxz(PI * 0.5, 0.0, 0.0)),
            InstanceData::new(Transform3D::from_xyz(-0.24, 0.01, 0.62).with_euler_yxz(-PI * 0.5, 0.0, 0.0)),
            InstanceData::new(Transform3D::from_xyz(0.46, 0.02, 0.44).with_euler_yxz(-PI * 0.25, 0.0, 0.0)),
        ],
    );

    let koi_orbit_inner = scene.add_group_node(
        "池塘内圈锦鲤",
        Transform3D::from_translation(koi_center + Vec3::new(0.0, -0.06, 0.0)),
    );
    let koi_inner_node = scene.add_mesh_node("内圈锦鲤", koi_mesh, foliage_mat, Transform3D::IDENTITY);
    scene.set_parent(koi_inner_node, Some(koi_orbit_inner));
    scene.set_cast_shadows(koi_inner_node, false);
    scene.set_instances(
        koi_inner_node,
        vec![
            InstanceData::new(Transform3D::from_xyz(0.36, 0.0, 0.0).with_euler_yxz(PI, 0.0, 0.0)),
            InstanceData::new(Transform3D::from_xyz(-0.34, 0.02, 0.14)),
            InstanceData::new(Transform3D::from_xyz(0.0, -0.01, -0.36).with_euler_yxz(-PI * 0.5, 0.0, 0.0)),
        ],
    );

    // 15. 多层次首尾相接循环动画剪辑
    let eco_nodes = EcoAnimNodes {
        blades: blades_node,
        vane: vane_node,
        waterwheel: waterwheel_node,
        gazebo_lantern: gazebo_lantern_node,
        islet_a,
        islet_b,
        islet_c,
        sanctuary: sanctuary_node,
        crystal_core: crystal_core_node,
        crystal_ring: crystal_ring_node,
        boat: boat_node,
        boat_origin,
        airship_orbit,
        airship_body: airship_node,
        airship_prop: airship_prop_node,
        clouds_high: cloud_orbit_high,
        clouds_low: cloud_orbit_low,
        birds_high: bird_orbit_high,
        birds_flap_orbit: bird_orbit_flap,
        lead_a_lw,
        lead_a_rw,
        lead_b_lw,
        lead_b_rw,
        koi_outer: koi_orbit_outer,
        koi_inner: koi_orbit_inner,
    };
    let eco_clip = build_ecology_clip(eco_nodes);
    let player = AnimationPlayer::new(vec![eco_clip]);

    // 16. 五重 GPU 实例化三维粒子系统（季节粒子 + 瀑布水雾 + 水车飞溅水花 + 木屋炊烟 + 晶石圣坛升腾星尘）
    let particle_cube = scene.add_mesh(MeshData::cube(1.0));
    let season_particle_mat = scene.add_material3d(Material3D::emissive(Color::WHITE, 1.05));
    let season_p_node = scene.add_mesh_node("季节生态粒子", particle_cube, season_particle_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(season_p_node, false);

    let mist_mat = scene.add_material3d(Material3D::emissive(Color::hex(0xdaf4ff), 0.92));
    let mist_p_node = scene.add_mesh_node("瀑布飞溅水雾", particle_cube, mist_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(mist_p_node, false);

    let splash_p_node = scene.add_mesh_node("水车飞溅水花", particle_cube, mist_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(splash_p_node, false);

    let smoke_mat = scene.add_material3d(Material3D::standard(Color::hex(0xeef2f8)).with_roughness(0.95));
    let smoke_p_node = scene.add_mesh_node("木屋烟囱炊烟", particle_cube, smoke_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(smoke_p_node, false);

    let crystal_p_mat = scene.add_material3d(Material3D::emissive(Color::hex(0x62ecff), 2.2));
    let crystal_p_node = scene.add_mesh_node("圣坛晶石星尘", particle_cube, crystal_p_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(crystal_p_node, false);

    let particles = ParticleSystem3D::new();
    let season_emitter = particles.add_emitter(
        season_p_node,
        season_particle_config(initial_season, initial_particles),
        &scene,
    );

    let wf_pos = Vec3::new(5.0 * VOXEL, -0.6 * VOXEL, (cliff_lip_z as f32 + 2.2) * VOXEL);
    let mist_emitter = particles.add_emitter(
        mist_p_node,
        ParticleOptions {
            max_particles: 220,
            emit_rate: 85.0,
            lifetime: [1.3, 2.7],
            origin: wf_pos,
            shape: EmitterShape::Box { half_extents: Vec3::new(0.46, 0.16, 0.14) },
            initial_velocity: Vec3::new(0.0, -0.88, 0.16),
            velocity_spread: Vec3::new(0.30, 0.36, 0.22),
            gravity: Vec3::new(0.0, -1.05, 0.0),
            wind: Vec3::new(0.05, 0.0, 0.08),
            turbulence: 0.45,
            swirl: 0.0,
            drag: 0.35,
            size_start: 0.060,
            size_end: 0.015,
            size_variance: 0.45,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 1.5,
            color_start: [0.85, 0.96, 1.0, 0.85],
            color_end: [0.95, 0.99, 1.0, 0.0],
            color_variance: 0.08,
            min_y: -4.8,
            prewarm_seconds: 2.0,
            enabled: true,
        },
        &scene,
    );

    // 溪畔水车旋转溅起的细腻水珠
    let wheel_splash_pos = watermill_origin + Vec3::new(12.5 * VOXEL, 1.6 * VOXEL, 0.5 * VOXEL);
    let wheel_splash_emitter = particles.add_emitter(
        splash_p_node,
        ParticleOptions {
            max_particles: 90,
            emit_rate: 42.0,
            lifetime: [0.6, 1.2],
            origin: wheel_splash_pos,
            shape: EmitterShape::Box { half_extents: Vec3::new(0.14, 0.12, 0.28) },
            initial_velocity: Vec3::new(0.12, 0.55, 0.45),
            velocity_spread: Vec3::new(0.22, 0.28, 0.28),
            gravity: Vec3::new(0.0, -2.4, 0.0),
            wind: Vec3::ZERO,
            turbulence: 0.25,
            swirl: 0.0,
            drag: 0.30,
            size_start: 0.036,
            size_end: 0.012,
            size_variance: 0.35,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 2.0,
            color_start: [0.82, 0.96, 1.0, 0.9],
            color_end: [0.95, 0.99, 1.0, 0.0],
            color_variance: 0.06,
            min_y: -0.5,
            prewarm_seconds: 1.2,
            enabled: true,
        },
        &scene,
    );

    // 烟囱顶端坐标按木屋旋转 yaw 换算到世界空间
    let (sy, cy) = cottage_yaw.sin_cos();
    let local_flue = Vec3::new(10.5 * VOXEL, 45.6 * VOXEL, -7.5 * VOXEL);
    let chimney_world = cottage_origin
        + Vec3::new(local_flue.x * cy + local_flue.z * sy, local_flue.y, -local_flue.x * sy + local_flue.z * cy);
    let smoke_emitter = particles.add_emitter(
        smoke_p_node,
        ParticleOptions {
            max_particles: 38,
            emit_rate: 8.5,
            lifetime: [2.6, 4.4],
            origin: chimney_world,
            shape: EmitterShape::Cone { radius: 0.05, angle: 0.20 },
            initial_velocity: Vec3::new(0.08, 0.52, -0.04),
            velocity_spread: Vec3::new(0.06, 0.10, 0.06),
            gravity: Vec3::new(0.0, 0.05, 0.0),
            wind: Vec3::new(0.14, 0.0, -0.05),
            turbulence: 0.24,
            swirl: 0.0,
            drag: 0.45,
            size_start: 0.050,
            size_end: 0.125,
            size_variance: 0.28,
            non_uniform_scale: Vec3::new(1.0, 0.85, 1.0),
            spin_speed: 0.7,
            color_start: [0.86, 0.89, 0.94, 0.75],
            color_end: [0.95, 0.97, 1.0, 0.0],
            color_variance: 0.05,
            min_y: -2.0,
            prewarm_seconds: 3.0,
            enabled: true,
        },
        &scene,
    );

    // 晶石圣坛缓缓升腾旋舞的魔力光粒
    let crystal_emitter = particles.add_emitter(
        crystal_p_node,
        ParticleOptions {
            max_particles: 80,
            emit_rate: 22.0,
            lifetime: [2.4, 4.0],
            origin: sanctuary_pos + Vec3::new(0.0, 12.0 * VOXEL, 0.0),
            shape: EmitterShape::Ring { radius: 0.55, thickness: 0.24 },
            initial_velocity: Vec3::new(0.0, 0.34, 0.0),
            velocity_spread: Vec3::new(0.14, 0.12, 0.14),
            gravity: Vec3::new(0.0, 0.06, 0.0),
            wind: Vec3::ZERO,
            turbulence: 0.55,
            swirl: 0.85,
            drag: 0.50,
            size_start: 0.036,
            size_end: 0.010,
            size_variance: 0.35,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 2.2,
            color_start: [0.45, 2.2, 3.0, 1.0],
            color_end: [2.4, 1.8, 0.6, 0.0],
            color_variance: 0.18,
            min_y: -2.0,
            prewarm_seconds: 3.0,
            enabled: true,
        },
        &scene,
    );

    let total_voxels = terrain_vol.len()
        + forest_vol.len()
        + bridge_vol.len()
        + pier_vol.len()
        + boat_vol.len()
        + cottage_vol.len()
        + windmill_tower_vol.len()
        + windmill_blades_vol.len()
        + windmill_vane_vol.len()
        + watermill_vol.len()
        + waterwheel_vol.len()
        + gazebo_vol.len()
        + gazebo_lantern_vol.len()
        + airship_body_vol.len()
        + airship_prop_vol.len()
        + lantern_vol.len() * 8
        + islet_a_vol.len()
        + islet_b_vol.len()
        + islet_c_vol.len()
        + sanctuary_vol.len()
        + crystal_core_vol.len()
        + crystal_ring_vol.len()
        + water_voxel_count
        + cloud_voxels;

    let world = IslandWorld {
        scene,
        player,
        particles,
        season_emitter,
        mist_emitter,
        wheel_splash_emitter,
        smoke_emitter,
        crystal_emitter,
        terrain_vol,
        terrain_mesh,
        forest_vol,
        forest_mesh,
        bridge_vol,
        bridge_mesh,
        cottage_vol,
        cottage_mesh,
        windmill_tower_vol,
        windmill_tower_mesh,
        watermill_vol,
        watermill_mesh,
        gazebo_vol,
        gazebo_mesh,
        islet_a_vol,
        islet_a_mesh,
        islet_b_vol,
        islet_b_mesh,
        islet_c_vol,
        islet_c_mesh,
        sanctuary_vol,
        sanctuary_mesh,
        water_mat,
        window_glow_mat,
        lantern_glow_mat,
        crystal_glow_mat,
        season_particle_mat,
        cloud_mat,
        cottage_node,
        windmill_node,
        watermill_node,
        gazebo_node,
        airship_node,
        sanctuary_node,
        tree_anchor_pos: Vec3::new(41.0 * VOXEL, 52.0 * VOXEL, -4.0 * VOXEL),
        waterfall_anchor_pos: Vec3::new(5.0 * VOXEL, 4.0 * VOXEL, (cliff_lip_z as f32 + 2.0) * VOXEL),
        total_voxels,
    };
    apply_season_and_lighting(&world, initial_season, TimeOfDay::Day, initial_particles, true, 0.26, true, 1.05, false);
    world
}

fn season_particle_config(season: Season, count: usize) -> ParticleOptions {
    let center = Vec3::new(0.0, 5.4, 0.0);
    let box_ext = Vec3::new(8.6, 3.4, 8.6);
    match season {
        Season::Spring => ParticleOptions::sakura_petals(center, box_ext, count),
        Season::Summer => ParticleOptions::fireflies(Vec3::new(0.2, 2.2, 0.4), 5.2, count),
        Season::Autumn => ParticleOptions::autumn_leaves(center, box_ext, count),
        Season::Winter => ParticleOptions::snowflakes(Vec3::new(0.0, 6.6, 0.0), Vec3::new(9.2, 3.6, 9.2), count),
    }
}

struct EcoAnimNodes {
    blades: NodeId,
    vane: NodeId,
    waterwheel: NodeId,
    gazebo_lantern: NodeId,
    islet_a: NodeId,
    islet_b: NodeId,
    islet_c: NodeId,
    sanctuary: NodeId,
    crystal_core: NodeId,
    crystal_ring: NodeId,
    boat: NodeId,
    boat_origin: Vec3,
    airship_orbit: NodeId,
    airship_body: NodeId,
    airship_prop: NodeId,
    clouds_high: NodeId,
    clouds_low: NodeId,
    birds_high: NodeId,
    birds_flap_orbit: NodeId,
    lead_a_lw: NodeId,
    lead_a_rw: NodeId,
    lead_b_lw: NodeId,
    lead_b_rw: NodeId,
    koi_outer: NodeId,
    koi_inner: NodeId,
}

fn build_ecology_clip(n: EcoAnimNodes) -> AnimationClip {
    let mut tracks = Vec::new();
    let steps = 48usize;
    let dur = 24.0_f32;

    let mut t_base = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        t_base.push((i as f32 / steps as f32) * dur);
    }

    let add_axis_spin = |tracks: &mut Vec<AnimationTrack>, target: NodeId, axis: Vec3, turns: f32, sub_steps: usize| {
        let mut ts = Vec::with_capacity(sub_steps + 1);
        let mut qs = Vec::with_capacity(sub_steps + 1);
        for i in 0..=sub_steps {
            let u = i as f32 / sub_steps as f32;
            ts.push(u * dur);
            qs.push(Quat::from_axis_angle(axis, u * TAU * turns));
        }
        tracks.push(AnimationTrack { target, interpolation: Interpolation::Linear, times: ts, output: AnimationOutput::Rotations(qs) });
    };

    // 1. 风车木帆（4 圈/24s） + 溪畔大水车轮（6 圈/24s）
    add_axis_spin(&mut tracks, n.blades, Vec3::Z, -4.0, steps);
    add_axis_spin(&mut tracks, n.waterwheel, Vec3::X, 6.0, steps);

    // 2. 风车塔顶鎏金风向标随阵风柔和摇摆
    let mut vane_r = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        let yaw = (u * TAU * 2.0).sin() * 0.48 + (u * TAU * 5.0).sin() * 0.16;
        vane_r.push(Quat::from_axis_angle(Vec3::Y, yaw));
    }
    tracks.push(AnimationTrack {
        target: n.vane,
        interpolation: Interpolation::Linear,
        times: t_base.clone(),
        output: AnimationOutput::Rotations(vane_r),
    });

    // 3. 观景凉亭悬垂暖金宫灯微风钟摆摇曳
    let mut gl_r = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        let pitch = (u * TAU * 4.0).sin() * 0.11;
        let roll = (u * TAU * 3.0 + 0.8).sin() * 0.08;
        gl_r.push(Quat::from_euler_yxz(0.0, pitch, roll));
    }
    tracks.push(AnimationTrack {
        target: n.gazebo_lantern,
        interpolation: Interpolation::Linear,
        times: t_base.clone(),
        output: AnimationOutput::Rotations(gl_r),
    });

    // 4. 四座卫星浮岛错相呼吸悬浮 + 轻微优雅自转摇曳
    let mut pos_a = Vec::with_capacity(steps + 1);
    let mut rot_a = Vec::with_capacity(steps + 1);
    let mut pos_b = Vec::with_capacity(steps + 1);
    let mut rot_b = Vec::with_capacity(steps + 1);
    let mut pos_c = Vec::with_capacity(steps + 1);
    let mut rot_c = Vec::with_capacity(steps + 1);
    let mut pos_s = Vec::with_capacity(steps + 1);
    let mut rot_s = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        pos_a.push(Vec3::new(7.3, 0.9 + (u * TAU * 2.0).sin() * 0.36, -1.6));
        rot_a.push(Quat::from_euler_yxz((u * TAU).sin() * 0.07, 0.0, (u * TAU * 2.0).cos() * 0.025));

        pos_b.push(Vec3::new(-7.1, -1.1 + (u * TAU * 2.0 + 2.1).sin() * 0.32, 3.9));
        rot_b.push(Quat::from_euler_yxz((u * TAU + 1.4).sin() * 0.06, (u * TAU * 2.0).sin() * 0.02, 0.0));

        pos_c.push(Vec3::new(5.5, 3.4 + (u * TAU * 3.0 + 4.2).sin() * 0.28, -7.9));
        rot_c.push(Quat::from_euler_yxz((u * TAU + 3.0).sin() * 0.08, 0.0, (u * TAU * 3.0).sin() * 0.02));

        pos_s.push(Vec3::new(-5.8, 3.2 + (u * TAU * 2.0 + 5.1).sin() * 0.30, -6.8));
        rot_s.push(Quat::from_euler_yxz((u * TAU + 4.5).sin() * 0.05, 0.0, (u * TAU * 2.0 + 1.0).cos() * 0.02));
    }
    tracks.push(AnimationTrack { target: n.islet_a, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(pos_a) });
    tracks.push(AnimationTrack { target: n.islet_a, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(rot_a) });
    tracks.push(AnimationTrack { target: n.islet_b, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(pos_b) });
    tracks.push(AnimationTrack { target: n.islet_b, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(rot_b) });
    tracks.push(AnimationTrack { target: n.islet_c, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(pos_c) });
    tracks.push(AnimationTrack { target: n.islet_c, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(rot_c) });
    tracks.push(AnimationTrack { target: n.sanctuary, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(pos_s) });
    tracks.push(AnimationTrack { target: n.sanctuary, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(rot_s) });

    // 5. 晶石圣坛核心（悬浮呼吸 + 匀速自转 + 脉动缩放）与外围符文碎石环（倾斜反向旋转）
    let mut core_pos = Vec::with_capacity(steps + 1);
    let mut core_scale = Vec::with_capacity(steps + 1);
    let mut ring_rot = Vec::with_capacity(steps + 1);
    let ring_tilt = Quat::from_euler_yxz(0.0, 0.28, 0.14);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        core_pos.push(Vec3::new(0.0, (15.0 + (u * TAU * 3.0).sin() * 1.8) * VOXEL, 0.0));
        let sc = 1.0 + (u * TAU * 6.0).sin() * 0.06;
        core_scale.push(Vec3::splat(sc));
        ring_rot.push(ring_tilt * Quat::from_axis_angle(Vec3::Y, -u * TAU * 3.0));
    }
    tracks.push(AnimationTrack { target: n.crystal_core, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(core_pos) });
    tracks.push(AnimationTrack { target: n.crystal_core, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Scales(core_scale) });
    add_axis_spin(&mut tracks, n.crystal_core, Vec3::Y, 4.0, steps);
    tracks.push(AnimationTrack { target: n.crystal_ring, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(ring_rot) });

    // 6. 湖畔小木船随波上下浮沉 + 真实横摇/纵摇
    let mut pos_boat = Vec::with_capacity(steps + 1);
    let mut rot_boat = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        pos_boat.push(Vec3::new(
            n.boat_origin.x,
            n.boat_origin.y + (u * TAU * 6.0).sin() * 0.40 * VOXEL,
            n.boat_origin.z,
        ));
        let yaw = 0.28 + (u * TAU * 2.0).sin() * 0.04;
        let pitch = (u * TAU * 6.0 + 0.6).sin() * 0.045;
        let roll = (u * TAU * 4.0).sin() * 0.075;
        rot_boat.push(Quat::from_euler_yxz(yaw, pitch, roll));
    }
    tracks.push(AnimationTrack { target: n.boat, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(pos_boat) });
    tracks.push(AnimationTrack { target: n.boat, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(rot_boat) });

    // 7. 天空飞艇巡航轨道（1 圈/24s）+ 机身波浪起伏俯仰 + 尾部四叶螺旋桨高速旋转（18 圈/24s，96 步确保每步 < 70° 无 slerp 歧义）
    add_axis_spin(&mut tracks, n.airship_orbit, Vec3::Y, 1.0, steps);
    let mut ship_pos = Vec::with_capacity(steps + 1);
    let mut ship_rot = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        let bob = (u * TAU * 3.0).sin() * 0.36;
        ship_pos.push(Vec3::new(7.6, bob, 0.0));
        let pitch = -(u * TAU * 3.0).cos() * 0.06;
        let roll = 0.09 + (u * TAU * 6.0).sin() * 0.035;
        // 机身朝向沿轨道切线方向 (-Z，即逆时针巡航机头朝前)
        ship_rot.push(Quat::from_euler_yxz(PI, pitch, roll));
    }
    tracks.push(AnimationTrack { target: n.airship_body, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Translations(ship_pos) });
    tracks.push(AnimationTrack { target: n.airship_body, interpolation: Interpolation::Linear, times: t_base.clone(), output: AnimationOutput::Rotations(ship_rot) });
    add_axis_spin(&mut tracks, n.airship_prop, Vec3::Z, 18.0, 96);

    // 8. 双层视差流云、双群飞鸟与双层交错游动锦鲤
    add_axis_spin(&mut tracks, n.clouds_high, Vec3::Y, 1.0, steps);
    add_axis_spin(&mut tracks, n.clouds_low, Vec3::Y, -1.0, steps);
    add_axis_spin(&mut tracks, n.birds_high, Vec3::Y, -2.0, steps);
    add_axis_spin(&mut tracks, n.birds_flap_orbit, Vec3::Y, 3.0, steps);
    add_axis_spin(&mut tracks, n.koi_outer, Vec3::Y, -5.0, steps);
    add_axis_spin(&mut tracks, n.koi_inner, Vec3::Y, 4.0, steps);

    // 9. 振翅大白鸟真实翼展扑扇动画（每秒扑扇 1 次，96 关键帧平滑展开与收拢）
    let wing_steps = 96usize;
    let mut tw = Vec::with_capacity(wing_steps + 1);
    let mut a_lw = Vec::with_capacity(wing_steps + 1);
    let mut a_rw = Vec::with_capacity(wing_steps + 1);
    let mut b_lw = Vec::with_capacity(wing_steps + 1);
    let mut b_rw = Vec::with_capacity(wing_steps + 1);
    for i in 0..=wing_steps {
        let u = i as f32 / wing_steps as f32;
        tw.push(u * dur);
        let flap_a = (u * TAU * 20.0).sin() * 0.56;
        let flap_b = (u * TAU * 18.0 + 1.5).sin() * 0.52;
        a_lw.push(Quat::from_axis_angle(Vec3::Z, flap_a));
        a_rw.push(Quat::from_axis_angle(Vec3::Z, -flap_a));
        b_lw.push(Quat::from_axis_angle(Vec3::Z, flap_b));
        b_rw.push(Quat::from_axis_angle(Vec3::Z, -flap_b));
    }
    tracks.push(AnimationTrack { target: n.lead_a_lw, interpolation: Interpolation::Linear, times: tw.clone(), output: AnimationOutput::Rotations(a_lw) });
    tracks.push(AnimationTrack { target: n.lead_a_rw, interpolation: Interpolation::Linear, times: tw.clone(), output: AnimationOutput::Rotations(a_rw) });
    tracks.push(AnimationTrack { target: n.lead_b_lw, interpolation: Interpolation::Linear, times: tw.clone(), output: AnimationOutput::Rotations(b_lw) });
    tracks.push(AnimationTrack { target: n.lead_b_rw, interpolation: Interpolation::Linear, times: tw, output: AnimationOutput::Rotations(b_rw) });

    // 高空飞鸟群柔和滑翔高度起伏
    let mut bird_h_pos = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        bird_h_pos.push(Vec3::new(0.0, 4.9 + (u * TAU * 3.0).sin() * 0.35, 0.0));
    }
    tracks.push(AnimationTrack {
        target: n.birds_high,
        interpolation: Interpolation::Linear,
        times: t_base,
        output: AnimationOutput::Translations(bird_h_pos),
    });

    AnimationClip { name: "浮空岛四季生态交响".to_owned(), duration: dur, tracks }
}

/// 一键同步季节色板、天空渐变 IBL、太阳方向色温、8 盏点光源与季节粒子
fn apply_season_and_lighting(
    world: &IslandWorld,
    season: Season,
    tod: TimeOfDay,
    particle_count: usize,
    bloom_on: bool,
    bloom_int: f32,
    ssao_on: bool,
    ssao_int: f32,
    rebuild_meshes: bool,
) {
    if rebuild_meshes {
        world.scene.replace_mesh(world.terrain_mesh, world.terrain_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.forest_mesh, world.forest_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.bridge_mesh, world.bridge_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.cottage_mesh, world.cottage_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.windmill_tower_mesh, world.windmill_tower_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.watermill_mesh, world.watermill_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.gazebo_mesh, world.gazebo_vol.to_mesh(season, VOXEL));
        world.scene.replace_mesh(world.islet_a_mesh, world.islet_a_vol.to_mesh(season, VOXEL * 0.92));
        world.scene.replace_mesh(world.islet_b_mesh, world.islet_b_vol.to_mesh(season, VOXEL * 0.92));
        world.scene.replace_mesh(world.islet_c_mesh, world.islet_c_vol.to_mesh(season, VOXEL * 0.90));
        world.scene.replace_mesh(world.sanctuary_mesh, world.sanctuary_vol.to_mesh(season, VOXEL * 0.92));
    }

    let (zenith, horizon, ground, sun_dir, sun_col, sun_int, ibl_int, exposure, glow_mul) = match (season, tod) {
        (Season::Spring, TimeOfDay::Day) => (
            Color::hex(0x2878e2),
            Color::hex(0xdaf0ff),
            Color::hex(0x88c2f4),
            Vec3::new(-0.55, -0.82, -0.42),
            [1.0, 0.97, 0.93],
            3.35,
            1.12,
            1.02,
            1.5,
        ),
        (Season::Summer, TimeOfDay::Day) => (
            Color::hex(0x1664d6),
            Color::hex(0xb8e6ff),
            Color::hex(0x6bb4f0),
            Vec3::new(-0.42, -0.92, -0.35),
            [1.0, 0.98, 0.90],
            3.75,
            1.10,
            1.04,
            1.8,
        ),
        (Season::Autumn, TimeOfDay::Day) => (
            Color::hex(0x3a64a8),
            Color::hex(0xffcc96),
            Color::hex(0xd6967a),
            Vec3::new(-0.78, -0.46, -0.48),
            [1.0, 0.78, 0.50],
            3.65,
            1.02,
            1.04,
            2.6,
        ),
        (Season::Winter, TimeOfDay::Day) => (
            Color::hex(0x3b66a8),
            Color::hex(0xdcebfa),
            Color::hex(0x90b6de),
            Vec3::new(-0.60, -0.62, -0.45),
            [0.88, 0.94, 1.0],
            2.95,
            1.05,
            1.02,
            3.6,
        ),
        (_, TimeOfDay::Sunset) => (
            Color::hex(0x263876),
            Color::hex(0xff985c),
            Color::hex(0x8e5662),
            Vec3::new(-0.88, -0.30, -0.38),
            [1.0, 0.62, 0.32],
            3.85,
            0.86,
            1.06,
            4.0,
        ),
        (_, TimeOfDay::Night) => (
            Color::hex(0x091126),
            Color::hex(0x1c325e),
            Color::hex(0x0f1c38),
            Vec3::new(0.45, -0.78, 0.42),
            [0.58, 0.74, 1.0],
            1.28,
            0.52,
            1.08,
            5.4,
        ),
    };

    world.scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Gradient { zenith, horizon, ground };
        env.ibl_intensity = ibl_int;
        env.exposure = exposure;
        env.bloom.enabled = bloom_on;
        env.bloom.intensity = bloom_int;
        env.bloom.threshold = 1.45;
        env.ssao.enabled = ssao_on;
        env.ssao.intensity = ssao_int;
        env.ssao.radius = 0.52;
    });

    world.scene.set_directional_light(Some(DirectionalLight {
        direction: sun_dir.normalize_or_zero(),
        color: sun_col,
        intensity: sun_int,
        cast_shadows: true,
        shadow_distance: 36.0,
    }));

    let lamp_power = if tod == TimeOfDay::Night {
        7.8
    } else if tod == TimeOfDay::Sunset || season == Season::Winter {
        4.0
    } else {
        0.55
    };
    let crystal_power = if tod == TimeOfDay::Night { 6.6 } else { 2.8 };
    // 8 盏动态点光源（现已由 3D Clustered Forward 管线驱动，可轻松扩展至 256 盏动态局部光）
    world.scene.set_point_lights(vec![
        // 1. 木屋门廊暖光（星夜与夕照投射柔和全向局部阴影）
        PointLight {
            position: Vec3::new(7.0 * VOXEL, 24.0 * VOXEL, -9.0 * VOXEL),
            color: [1.0, 0.74, 0.36],
            intensity: lamp_power,
            range: 9.5,
            cast_shadows: tod == TimeOfDay::Night,
        },
        // 2. 石桥西灯
        PointLight {
            position: Vec3::new(-19.0 * VOXEL, 14.0 * VOXEL, 43.0 * VOXEL),
            color: [1.0, 0.70, 0.32],
            intensity: lamp_power * 0.85,
            range: 7.5,
            cast_shadows: false,
        },
        // 3. 石桥东灯
        PointLight {
            position: Vec3::new(29.0 * VOXEL, 14.0 * VOXEL, 43.0 * VOXEL),
            color: [1.0, 0.72, 0.34],
            intensity: lamp_power * 0.85,
            range: 7.5,
            cast_shadows: false,
        },
        // 4. 风车石灯（贴合石灯笼实际灯芯高程，避免悬空照亮风车塔基）
        PointLight {
            position: Vec3::new(-34.0 * VOXEL, 21.0 * VOXEL, -4.0 * VOXEL),
            color: [1.0, 0.72, 0.34],
            intensity: lamp_power * 0.65,
            range: 6.5,
            cast_shadows: false,
        },
        // 5. 溪畔水车磨坊暖灯
        PointLight {
            position: Vec3::new(-26.0 * VOXEL, 14.0 * VOXEL, 1.0 * VOXEL),
            color: [1.0, 0.76, 0.40],
            intensity: lamp_power * 0.82,
            range: 7.5,
            cast_shadows: false,
        },
        // 6. 西南观景凉亭悬垂宫灯
        PointLight {
            position: Vec3::new(-42.0 * VOXEL, 20.0 * VOXEL, 32.0 * VOXEL),
            color: [1.0, 0.68, 0.30],
            intensity: lamp_power * 0.92,
            range: 8.5,
            cast_shadows: false,
        },
        // 7. 主岛底部水晶青蓝幽光
        PointLight {
            position: Vec3::new(0.0, -4.5, 0.0),
            color: [0.32, 0.86, 1.0],
            intensity: crystal_power,
            range: 10.5,
            cast_shadows: false,
        },
        // 8. 晶石圣坛副岛悬浮晶核星光
        PointLight {
            position: Vec3::new(-5.8, 3.2 + 15.0 * VOXEL, -6.8),
            color: [0.38, 0.92, 1.0],
            intensity: crystal_power * 1.1,
            range: 9.5,
            cast_shadows: false,
        },
    ]);

    let water_hex = match season {
        Season::Spring => 0x3ad6f2,
        Season::Summer => 0x22c2f5,
        Season::Autumn => 0x3eaac4,
        Season::Winter => 0xa0defa,
    };
    let w_lin = aureole_3d::color_to_linear_rgba(Color::hex(water_hex));
    world.scene.update_material3d(world.water_mat, |m| {
        m.base_color = w_lin;
        m.attenuation_color = [w_lin[0], w_lin[1], w_lin[2]];
        m.thickness = 0.85;
        m.roughness = if season == Season::Winter { 0.12 } else { 0.04 };
    });

    let win_lin = aureole_3d::color_to_linear_rgba(Color::hex(0xffb848));
    world.scene.update_material3d(world.window_glow_mat, |m| {
        m.emissive = [win_lin[0] * glow_mul, win_lin[1] * glow_mul, win_lin[2] * glow_mul];
    });
    let lan_lin = aureole_3d::color_to_linear_rgba(Color::hex(0xff9c30));
    world.scene.update_material3d(world.lantern_glow_mat, |m| {
        m.emissive = [lan_lin[0] * glow_mul * 1.15, lan_lin[1] * glow_mul * 1.15, lan_lin[2] * glow_mul * 1.15];
    });
    let cry_lin = aureole_3d::color_to_linear_rgba(Color::hex(0x4ee8ff));
    let cry_mul = if tod == TimeOfDay::Night { 4.8 } else { 2.4 };
    world.scene.update_material3d(world.crystal_glow_mat, |m| {
        m.emissive = [cry_lin[0] * cry_mul, cry_lin[1] * cry_mul, cry_lin[2] * cry_mul];
    });

    let (cloud_col, cloud_emissive) = match tod {
        TimeOfDay::Day => (aureole_3d::color_to_linear_rgba(Color::hex(0xffffff)), [0.04, 0.05, 0.06]),
        TimeOfDay::Sunset => (aureole_3d::color_to_linear_rgba(Color::hex(0xffcfb0)), [0.08, 0.04, 0.03]),
        TimeOfDay::Night => (aureole_3d::color_to_linear_rgba(Color::hex(0x6c86b4)), [0.07, 0.10, 0.18]),
    };
    world.scene.update_material3d(world.cloud_mat, |m| {
        m.base_color = cloud_col;
        m.emissive = cloud_emissive;
    });

    let p_emissive = match (season, tod) {
        (Season::Summer, TimeOfDay::Night) => [1.35, 1.25, 0.65],
        (Season::Summer, _) => [1.10, 1.00, 0.55],
        (Season::Winter, _) => [0.55, 0.62, 0.72],
        (Season::Spring, _) => [0.42, 0.30, 0.36],
        (Season::Autumn, _) => [0.38, 0.22, 0.12],
    };
    world.scene.update_material3d(world.season_particle_mat, |m| {
        m.base_color = [1.0, 1.0, 1.0, 1.0];
        m.emissive = p_emissive;
        m.roughness = 0.65;
    });

    if rebuild_meshes {
        world.particles.set_emitter_config(
            world.season_emitter,
            season_particle_config(season, particle_count),
            true,
            &world.scene,
        );
    }
    let _ = (world.mist_emitter, world.wheel_splash_emitter, world.smoke_emitter, world.crystal_emitter);
}

fn full_segmented<V: Clone + PartialEq + 'static>(
    selected: Signal<V>,
    options: impl IntoIterator<Item = (V, &'static str)>,
    compact: bool,
) -> Segmented<V> {
    let item = if compact {
        Style::new().grow(1).padding_x(5).font_size(11.5)
    } else {
        Style::new().grow(1).min_width(0).padding_x(6).font_size(12)
    };
    segmented(selected, options)
        .sliding(true)
        .style(&Style::new().width(pct(100)))
        .item_style(&item)
}

fn slider_row(label: &'static str, sig: Signal<f32>, min: f32, max: f32, fmt: impl Fn(f32) -> String + 'static) -> impl View {
    column()
        .gap(4)
        .child(
            row()
                .justify(Justify::SpaceBetween)
                .align(Align::Center)
                .child(text(label).font_size(12).color(tone(|p| p.muted)))
                .child(text(move || fmt(sig.get())).font_size(12).color(tone(|p| p.text))),
        )
        .child(slider(sig).range(min, max).full_width(true))
}

fn switch_row(label: &'static str, sig: Signal<bool>) -> impl View {
    row()
        .justify(Justify::SpaceBetween)
        .align(Align::Center)
        .child(text(label).font_size(12).color(tone(|p| p.text)))
        .child(switch(sig))
}

fn landmark_badge(label: &'static str, show: Signal<bool>) -> impl View {
    hud_pill(
        row()
            .gap(5)
            .align(Align::Center)
            .child(rect().size(6, 6).radius(999).background(Color::hex(0x3b82f6)))
            .child(text(label).font_size(11)),
    )
    .opacity(move || if show.get() { 1.0 } else { 0.0 })
}

fn app() -> impl View {
    let season_idx = signal(0u8);
    let tod_idx = signal(0u8);
    let shading_idx = signal(0u8);
    let gizmo_idx = signal(0u8);
    let camera_mode_idx = signal(0u8);
    let split_view = signal(false);
    let show_anchors = signal(true);
    let eco_playing = signal(true);
    let bloom_on = signal(true);
    let ssao_on = signal(true);
    let particle_target = signal(640.0_f32);

    let world = std::rc::Rc::new(build_island_world(Season::Spring, 640));
    let scene = world.scene.clone();
    let player = world.player.clone();
    let particles = world.particles.clone();

    let cam_main = OrbitCamera::new()
        .with_orbit(Vec3::new(0.0, 0.40, 0.1), 0.42, 0.34, 18.8)
        .with_distance_limits(2.4, 58.0)
        .with_damping(16.0);
    cam_main.set_fly_speed(8.5);

    let cam_top = OrbitCamera::new()
        .with_orbit(Vec3::new(0.0, 0.5, 0.0), 0.0, 1.48, 22.8)
        .with_distance_limits(6.0, 62.0);
    cam_top.set_orthographic(true);

    let gizmo = GizmoState::new();
    let main_handle = GpuSurfaceHandle::new();
    let stats_handle = RenderStatsHandle::new();

    let selected_label = signal(String::from("点击木屋/风车/水车/凉亭/飞艇/圣坛可用 3D Gizmo 变换"));
    let telemetry_text = signal(format!("准备就绪 · {:.1}万 方块", world.total_voxels as f32 / 10_000.0));

    let st_poll = stats_handle.clone();
    let ps_poll = particles.clone();
    let voxels_total = world.total_voxels;
    aureole::spawn_local(async move {
        loop {
            aureole::sleep(Duration::from_millis(250)).await;
            let s = st_poll.snapshot();
            let active_p = ps_poll.active_particle_count();
            if s.draw_calls > 0 {
                let fps_str = if s.fps >= 1.0 { format!("{:.0} FPS", s.fps) } else { "休眠".to_owned() };
                telemetry_text.set(format!(
                    "{fps_str} · {:.1}ms · {} DC · {:.1}k △ · {} 粒子 · {:.1}万 方块",
                    s.frame_ms,
                    s.draw_calls,
                    s.triangles as f32 / 1000.0,
                    active_p,
                    voxels_total as f32 / 10_000.0
                ));
            }
        }
    });

    let last_season = std::rc::Rc::new(std::cell::Cell::new(Season::Spring));
    let last_p_count = std::rc::Rc::new(std::cell::Cell::new(640usize));
    let world_sync = std::rc::Rc::clone(&world);
    let ls_sync = std::rc::Rc::clone(&last_season);
    let lp_sync = std::rc::Rc::clone(&last_p_count);

    let gizmo_mode_eff = gizmo.clone();
    let h_gizmo = main_handle.clone();
    aureole::effect(move || {
        let m = match gizmo_idx.get() {
            0 => GizmoMode::Translate,
            1 => GizmoMode::Rotate,
            _ => GizmoMode::Scale,
        };
        gizmo_mode_eff.set_mode(m);
        h_gizmo.request_redraw();
    });

    let cam_mode_eff = cam_main.clone();
    aureole::effect(move || {
        let mode = if camera_mode_idx.get() == 0 { CameraMode::Orbit } else { CameraMode::Fly };
        cam_mode_eff.set_mode(mode);
    });

    let player_eff = player.clone();
    let ps_eff = particles.clone();
    let h_play = main_handle.clone();
    aureole::effect(move || {
        let on = eco_playing.get();
        player_eff.set_playing(on);
        ps_eff.set_playing(on);
        if on {
            h_play.set_continuous(true);
        }
        h_play.request_redraw();
    });

    let preset_btn = |label: &'static str, preset: ViewPreset| {
        let c = cam_main.clone();
        let h = main_handle.clone();
        button(label).on_click(move || {
            camera_mode_idx.set(0);
            c.set_preset(preset);
            h.set_continuous(true);
            h.request_redraw();
        })
    };
    let cam_focus = cam_main.clone();
    let scene_focus = scene.clone();
    let h_focus = main_handle.clone();
    let quick_bar = row()
        .inset_right(px(14.0))
        .inset_top(px(14.0))
        .gap(6)
        .child(preset_btn("透视", ViewPreset::Perspective))
        .child(preset_btn("俯视", ViewPreset::Top))
        .child(preset_btn("等轴", ViewPreset::Isometric))
        .child(button("聚焦").on_click(move || {
            cam_focus.focus_bounds(scene_focus.world_bounds());
            h_focus.set_continuous(true);
            h_focus.request_redraw();
        }))
        .child(button(text(move || if split_view.get() { "单视口" } else { "双视口" })).on_click(move || {
            split_view.update(|v| *v = !*v);
        }));

    let perf_hud = hud_pill(text(move || telemetry_text.get()).font_size(11)).position(px(14.0), px(14.0));
    let pick_hud = hud_pill(text(move || selected_label.get()).font_size(11))
        .inset_left(px(14.0))
        .inset_bottom(px(14.0));

    let scene_pick_cb = scene.clone();
    let scene_box_cb = scene.clone();
    let gizmo_box = gizmo.clone();
    let tree_pos = world.tree_anchor_pos;
    let wf_pos = world.waterfall_anchor_pos;
    let cottage_node = world.cottage_node;
    let windmill_node = world.windmill_node;
    let watermill_node = world.watermill_node;
    let gazebo_node = world.gazebo_node;
    let airship_node = world.airship_node;
    let sanctuary_node = world.sanctuary_node;

    let main_vp = viewport_3d(scene.clone(), cam_main.clone())
        .format(SurfaceFormat::Srgb8)
        .handle(main_handle.clone())
        .animation(player.clone())
        .particles(particles.clone())
        .gizmo(gizmo.clone())
        .stats(stats_handle.clone())
        .pointer_lock_on_fly(false)
        .auto_theme(false)
        .sync(move |s| {
            let mode = match shading_idx.get() {
                0 => ShadingMode::Pbr,
                1 => ShadingMode::MatCap,
                2 => ShadingMode::WireframeOverlay,
                3 => ShadingMode::Normals,
                _ => ShadingMode::XRay,
            };
            s.set_shading_mode(mode);

            let season = Season::from_idx(season_idx.get());
            let tod = TimeOfDay::from_idx(tod_idx.get());
            let p_cnt = (particle_target.get().round() as usize).clamp(200, 10000);
            let season_changed = ls_sync.replace(season) != season;
            let count_changed = lp_sync.replace(p_cnt) != p_cnt;

            apply_season_and_lighting(
                &world_sync,
                season,
                tod,
                p_cnt,
                bloom_on.get(),
                if tod == TimeOfDay::Night || season == Season::Summer { 0.34 } else { 0.24 },
                ssao_on.get(),
                1.05,
                season_changed,
            );
            if count_changed && !season_changed {
                world_sync.particles.set_emitter_config(
                    world_sync.season_emitter,
                    season_particle_config(season, p_cnt),
                    false,
                    s,
                );
            }
        })
        .on_pick(move |hit| match hit {
            Some(h) => {
                let name = scene_pick_cb.node_name(h.node).unwrap_or_else(|| format!("节点 #{}", h.node.0));
                selected_label.set(format!("已选中：{name}（拖拽红/绿/蓝 Gizmo 手柄可实时变换）"));
            }
            None => selected_label.set("未选中对象 · 点击建筑/飞艇/浮岛可拖拽变换".to_owned()),
        })
        .on_box_select(move |items| {
            if items.is_empty() {
                selected_label.set("框选区域内无物体".to_owned());
            } else {
                let names: Vec<String> = items
                    .iter()
                    .take(4)
                    .filter_map(|it| scene_box_cb.node_name(it.node))
                    .collect();
                if let Some(first) = items.first() {
                    gizmo_box.select(Some(first.node));
                }
                selected_label.set(format!("框选命中 {} 项：{}", items.len(), names.join("、")));
            }
        })
        // 地标标注：转到岛后面时变淡，互相压住时离相机远的让开
        .anchor_occlusion(AnchorOcclusion::Dim)
        .anchor_declutter(true)
        .anchor_node(cottage_node, Vec3::new(0.0, 2.9, 0.0), landmark_badge("山丘木屋", show_anchors))
        .anchor_node(windmill_node, Vec3::new(0.0, 4.1, 0.0), landmark_badge("风车塔", show_anchors))
        .anchor_node(watermill_node, Vec3::new(0.0, 1.5, 0.0), landmark_badge("溪畔水车", show_anchors))
        .anchor_node(gazebo_node, Vec3::new(0.0, 2.1, 0.0), landmark_badge("观景凉亭", show_anchors))
        .anchor_node(airship_node, Vec3::new(0.0, 0.85, 0.0), landmark_badge("天空飞艇", show_anchors))
        .anchor_node(sanctuary_node, Vec3::new(0.0, 1.65, 0.0), landmark_badge("晶石圣坛", show_anchors))
        .anchor(move || tree_pos, landmark_badge("四季古树", show_anchors))
        .anchor(move || wf_pos, landmark_badge("翡翠飞瀑", show_anchors))
        .overlay(perf_hud)
        .overlay(quick_bar)
        .overlay(pick_hud);

    let sec_vp_scene = scene.clone();
    let sec_vp_cam = cam_top.clone();
    let sec_vp_gizmo = gizmo.clone();

    let stage_area = row()
        .grow(1)
        .min_width(0)
        .min_height(0)
        .gap(10)
        .child(main_vp)
        .child_when(move || split_view.get(), move || {
            viewport_3d(sec_vp_scene.clone(), sec_vp_cam.clone())
                .auto_theme(false)
                .continuous(move || eco_playing.get())
                .gizmo(sec_vp_gizmo.clone())
                .overlay(hud_pill(text("共享场景 · 正交俯视联动").font_size(11)).position(px(12.0), px(12.0)))
                .width(340)
                .full_height(true)
        });

    let select_target_btn = |label: &'static str, target: Option<NodeId>, msg: &'static str| {
        let g = gizmo.clone();
        let h = main_handle.clone();
        button(label).grow(1).on_click(move || {
            g.select(target);
            selected_label.set(msg.to_owned());
            h.request_redraw();
        })
    };

    let inspector = column()
        .width(256)
        .full_height(true)
        .padding(12)
        .gap(9)
        .radius(12)
        .background(tone(|p| p.surface))
        .border(1, tone(|p| p.line))
        .child(
            column()
                .gap(5)
                .child(text("四季生态").font_size(12).color(tone(|p| p.muted)))
                .child(full_segmented(
                    season_idx,
                    [
                        (0u8, Season::Spring.label()),
                        (1, Season::Summer.label()),
                        (2, Season::Autumn.label()),
                        (3, Season::Winter.label()),
                    ],
                    false,
                )),
        )
        .child(
            column()
                .gap(5)
                .child(text("大气时段与光影").font_size(12).color(tone(|p| p.muted)))
                .child(full_segmented(tod_idx, [(0u8, "晴日"), (1, "夕照"), (2, "星夜")], false)),
        )
        .child(
            column()
                .gap(5)
                .child(text("相机模式与操控").font_size(12).color(tone(|p| p.muted)))
                .child(full_segmented(camera_mode_idx, [(0u8, "轨道 Orbit"), (1, "飞行 WASD")], false)),
        )
        .child(
            column()
                .gap(5)
                .child(text("3D 变换操控器（Gizmo）").font_size(12).color(tone(|p| p.muted)))
                .child(full_segmented(gizmo_idx, [(0u8, "移动"), (1, "旋转"), (2, "缩放")], false))
                .child(
                    row()
                        .gap(5)
                        .child(select_target_btn("木屋", Some(cottage_node), "已选中：山丘木屋（拖拽红/绿/蓝手柄变换）"))
                        .child(select_target_btn("风车", Some(windmill_node), "已选中：生态风车（拖拽红/绿/蓝手柄变换）"))
                        .child(select_target_btn("水车", Some(watermill_node), "已选中：溪畔水车磨坊（拖拽红/绿/蓝手柄变换）")),
                )
                .child(
                    row()
                        .gap(5)
                        .child(select_target_btn("凉亭", Some(gazebo_node), "已选中：西南观景凉亭（拖拽红/绿/蓝手柄变换）"))
                        .child(select_target_btn("飞艇", Some(airship_node), "已选中：巡航天空飞艇（拖拽红/绿/蓝手柄变换）"))
                        .child(select_target_btn("取消", None, "已隐藏 3D 操控器")),
                ),
        )
        .child(
            column()
                .gap(7)
                .child(text("GPU 粒子压测与生态开关").font_size(12).color(tone(|p| p.muted)))
                .child(slider_row("季节粒子密度", particle_target, 200.0, 10000.0, |v| {
                    format!("{} 个", v.round() as u32)
                }))
                .child(switch_row("生态动画与粒子", eco_playing))
                .child(switch_row("3D 世界锚定地标", show_anchors)),
        )
        .child(
            column()
                .gap(7)
                .child(text("渲染与后处理").font_size(12).color(tone(|p| p.muted)))
                .child(full_segmented(
                    shading_idx,
                    [(0u8, "PBR"), (1, "MatCap"), (2, "线框"), (3, "法线"), (4, "X-Ray")],
                    true,
                ))
                .child(switch_row("5 级物理 HDR Bloom", bloom_on))
                .child(switch_row("半分辨率保边 SSAO", ssao_on)),
        )
        .child(rect().grow(1))
        .child(
            text("左键旋转/点击 · 右键/Shift平移 · 滚轮缩放 · Ctrl框选 · 飞行用WASD+QE")
                .font_size(11)
                .color(tone(|p| p.muted)),
        );

    let bar = top_bar("Aureole 3D · 四季体素浮空小岛")
        .integrated(true)
        .trailing(text("80万级体素 · 水车/凉亭/飞艇/圣坛 · 多重生态动画 · 物理水折射").font_size(11).color(tone(|p| p.muted)));

    column()
        .full_size(true)
        .background(tone(|p| p.background))
        .child(bar)
        .child(row().grow(1).min_height(0).padding(12).gap(12).child(stage_area).child(inspector))
}

fn main() {
    App::new(app)
        .title("Aureole 3D · 四季生态体素浮空小岛")
        .size(1280, 800)
        .theme(Look::floating())
        .window(shell_window)
        .run();
}
