//! 灯光、程序化工作棚环境光（Studio IBL）、Radiance `.hdr` 纯 Rust 解码器与无限参考网格配置。

use std::sync::Arc;

use aureole::Color;

use crate::math::Vec3;

/// 线性浮点 HDR 图像（RGBA32F，直通 alpha）。作为环境贴图时使用等距柱状投影。
#[derive(Clone, Debug)]
pub struct HdrImage {
    /// 像素宽
    pub width: u32,
    /// 像素高
    pub height: u32,
    /// 线性 HDR RGBA 像素（`width * height * 4`）。共享的：环境设置每帧交给渲染时不复制像素
    pub rgba: Arc<[f32]>,
}

/// 同一份像素（共享的同一块）直接算相等，不逐个比
impl PartialEq for HdrImage {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && (Arc::ptr_eq(&self.rgba, &other.rgba) || self.rgba == other.rgba)
    }
}

impl HdrImage {
    /// 构造一张处处同色的均匀线性 HDR 环境贴图（常用于均匀环境照明或白炉能量守恒校验）
    pub fn uniform(rgb: [f32; 3]) -> Self {
        let (width, height) = (4u32, 2u32);
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            rgba.extend_from_slice(&[rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0), 1.0]);
        }
        Self { width, height, rgba: rgba.into() }
    }

    /// 从标准 Radiance `.hdr`（RGBE，兼容旧版 RLE 与未压缩格式）字节流解码线性 HDR 环境贴图，零第三方依赖
    pub fn from_radiance_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = 0usize;
        // 1. 跳过头信息直到空行
        let mut saw_header = false;
        while cursor < bytes.len() {
            let line_end = bytes[cursor..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |p| cursor + p);
            let line = &bytes[cursor..line_end];
            let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
            cursor = (line_end + 1).min(bytes.len());
            if trimmed.starts_with(b"#?RADIANCE") || trimmed.starts_with(b"#?RGBE") {
                saw_header = true;
            }
            if trimmed.is_empty() {
                break;
            }
        }
        if !saw_header {
            return Err("不是有效的 Radiance .hdr 文件头".to_owned());
        }
        // 2. 读取分辨率行（如 "-Y 512 +X 1024"）
        let res_end = bytes[cursor..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |p| cursor + p);
        let res_line = std::str::from_utf8(&bytes[cursor..res_end]).map_err(|e| format!("分辨率行编码无效：{e}"))?.trim();
        cursor = (res_end + 1).min(bytes.len());
        let parts: Vec<&str> = res_line.split_whitespace().collect();
        if parts.len() != 4 {
            return Err(format!("无法解析 .hdr 分辨率行：{res_line}"));
        }
        let height: u32 = parts[1].parse().map_err(|_| format!("无效高度：{}", parts[1]))?;
        let width: u32 = parts[3].parse().map_err(|_| format!("无效宽度：{}", parts[3]))?;
        if width == 0 || height == 0 || width > 16384 || height > 8192 {
            return Err(format!("不支持的 .hdr 尺寸：{width}x{height}"));
        }

        let w = width as usize;
        let h = height as usize;
        let mut rgbe = vec![0u8; w * h * 4];
        let mut scanline = vec![0u8; w * 4];

        for y in 0..h {
            if cursor + 4 > bytes.len() {
                return Err("提前遇到 .hdr 文件尾".to_owned());
            }
            // 新版 RLE 扫描行头：[2, 2, w_hi, w_lo]
            if (8..=0x7fff).contains(&w) && bytes[cursor] == 2 && bytes[cursor + 1] == 2 && (bytes[cursor + 2] & 0x80) == 0 {
                let scan_w = ((bytes[cursor + 2] as usize) << 8) | (bytes[cursor + 3] as usize);
                if scan_w != w {
                    return Err(format!("RLE 扫描行宽不匹配：{scan_w} != {w}"));
                }
                cursor += 4;
                for ch in 0..4 {
                    let mut x = 0usize;
                    while x < w {
                        if cursor >= bytes.len() {
                            return Err("RLE 解码越界".to_owned());
                        }
                        let code = bytes[cursor];
                        cursor += 1;
                        if code > 128 {
                            let run = (code - 128) as usize;
                            if cursor >= bytes.len() || x + run > w {
                                return Err("RLE 重复段越界".to_owned());
                            }
                            let val = bytes[cursor];
                            cursor += 1;
                            for _ in 0..run {
                                scanline[x * 4 + ch] = val;
                                x += 1;
                            }
                        } else {
                            let count = code as usize;
                            if count == 0 || cursor + count > bytes.len() || x + count > w {
                                return Err("RLE 原始段越界".to_owned());
                            }
                            for k in 0..count {
                                scanline[(x + k) * 4 + ch] = bytes[cursor + k];
                            }
                            cursor += count;
                            x += count;
                        }
                    }
                }
                rgbe[y * w * 4..(y + 1) * w * 4].copy_from_slice(&scanline);
            } else {
                // 未压缩 RGBE 行
                let need = w * 4;
                if cursor + need > bytes.len() {
                    return Err("未压缩 .hdr 数据不足".to_owned());
                }
                rgbe[y * need..(y + 1) * need].copy_from_slice(&bytes[cursor..cursor + need]);
                cursor += need;
            }
        }

        let mut rgba = Vec::with_capacity(w * h * 4);
        for px in rgbe.as_chunks::<4>().0 {
            if px[3] == 0 {
                rgba.extend_from_slice(&[0.0, 0.0, 0.0, 1.0]);
            } else {
                let scale = 2.0_f32.powi(i32::from(px[3]) - 136);
                rgba.push((f32::from(px[0]) + 0.5) * scale);
                rgba.push((f32::from(px[1]) + 0.5) * scale);
                rgba.push((f32::from(px[2]) + 0.5) * scale);
                rgba.push(1.0);
            }
        }
        Ok(Self { width, height, rgba: rgba.into() })
    }
}

/// 场景背景与环境光照来源
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum EnvironmentBackdrop {
    /// 内置高质感摄影棚柔光箱环境（开箱即自带精致金属高光与柔和环境反射）
    Studio,
    /// 物理渐变天空（晴空/地平线/暖地面反射）
    Sky,
    /// 自定义三段式大气渐变天空与同步 IBL 环境光（天顶 / 地平线 / 地面反射色 + 柔光太阳方向）
    Gradient {
        /// 天顶色调
        zenith: Color,
        /// 地平线雾气与大气散射色调
        horizon: Color,
        /// 下半球反射基调
        ground: Color,
    },
    /// 纯色背景（自动搭配内置 Studio IBL 照明，适合融入产品 UI 卡片）
    Solid(Color),
    /// 透明背景（直接透出下层 Aureole UI 卡片或窗口材质，适合悬浮 3D 产品展示）
    Transparent,
}

/// 色调映射曲线
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ToneMapping {
    /// AgX Filmic（高光柔和过渡、高饱和不偏色，行业标杆）
    #[default]
    AgX,
    /// ACES Filmic（经典电影感高对比）
    Aces,
    /// 不做色调映射（线性直出，适合纯数据可视化或校验）
    None,
}

/// 物理级多级金字塔 HDR 辉光（Bloom）后处理配置
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BloomOptions {
    /// 是否启用 HDR 辉光（默认 `true`，仅作用于超过阈值的真实 HDR 高光/自发光）
    pub enabled: bool,
    /// 提取阈值（线性 HDR 亮度，默认 `1.15`）
    pub threshold: f32,
    /// 叠加混合强度（默认 `0.26`，克制细腻无光污染）
    pub intensity: f32,
    /// 阈值软过渡膝盖系数（`0.0..=1.0`，默认 `0.5`）
    pub soft_knee: f32,
}

impl Default for BloomOptions {
    fn default() -> Self {
        Self { enabled: true, threshold: 1.65, intensity: 0.24, soft_knee: 0.45 }
    }
}

/// 屏幕空间环境光遮蔽（SSAO）后处理配置（强化凹角、接触缝隙与雕塑暗部立体感）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SsaoOptions {
    /// 是否启用半分辨率边缘保持 SSAO（默认 `true`）
    pub enabled: bool,
    /// 采样半球世界半径（默认 `0.55`）
    pub radius: f32,
    /// 遮蔽压暗强度（默认 `1.05`）
    pub intensity: f32,
    /// 自遮蔽深度防抖偏移（默认 `0.025`）
    pub bias: f32,
}

impl Default for SsaoOptions {
    fn default() -> Self {
        Self { enabled: true, radius: 0.55, intensity: 1.05, bias: 0.025 }
    }
}

/// 物理距离雾与指数高度大气雾配置（支持迎光方向太阳米氏前向散射）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FogOptions {
    /// 是否启用大气雾（默认 `false`）
    pub enabled: bool,
    /// 雾效基色（线性 RGB）
    pub color: [f32; 3],
    /// 指数距离雾浓度（常规室外 `0.006..0.04`，越大越浓）
    pub density: f32,
    /// 起雾前净空距离（世界单位，默认 `4.0`）
    pub start: f32,
    /// 高度雾基准海平面高度（世界 Y 坐标，默认 `0.0`）
    pub height_base: f32,
    /// 高度雾垂直衰减率（`0.0` 表示均匀距离雾，`> 0.0` 时低洼处雾气更浓、高处更通透）
    pub height_falloff: f32,
    /// 最大雾效遮蔽上限（`0.0..=1.0`，默认 `0.92`）
    pub max_opacity: f32,
    /// 迎光方向太阳前向散射着色（线性 RGB）
    pub inscattering_color: [f32; 3],
    /// 迎光散射强度（默认 `0.35`）
    pub inscattering_intensity: f32,
}

impl Default for FogOptions {
    fn default() -> Self {
        let base = Color::hex(0xc8dcf0).to_linear();
        let sun = Color::hex(0xffe6bd).to_linear();
        Self {
            enabled: false,
            color: [base[0], base[1], base[2]],
            density: 0.018,
            start: 4.0,
            height_base: 0.0,
            height_falloff: 0.0,
            max_opacity: 0.92,
            inscattering_color: [sun[0], sun[1], sun[2]],
            inscattering_intensity: 0.35,
        }
    }
}

impl FogOptions {
    /// 构造纯指数距离大气雾并启用
    pub fn distance(color: Color, density: f32, start: f32) -> Self {
        let lin = color.to_linear();
        Self {
            enabled: true,
            color: [lin[0], lin[1], lin[2]],
            density: density.max(0.0),
            start: start.max(0.0),
            height_falloff: 0.0,
            ..Self::default()
        }
    }

    /// 构造指数距离 + 低洼高度大气雾（适合云海、峡谷晨雾与大景深氛围）
    pub fn height(color: Color, density: f32, start: f32, height_base: f32, height_falloff: f32) -> Self {
        let lin = color.to_linear();
        Self {
            enabled: true,
            color: [lin[0], lin[1], lin[2]],
            density: density.max(0.0),
            start: start.max(0.0),
            height_base,
            height_falloff: height_falloff.max(0.0),
            ..Self::default()
        }
    }

    /// 设置 sRGB 雾色
    pub fn with_color(mut self, color: Color) -> Self {
        let lin = color.to_linear();
        self.color = [lin[0], lin[1], lin[2]];
        self
    }

    /// 设置最大雾效不透明度上限（`0.0..=1.0`）
    pub fn with_max_opacity(mut self, max_opacity: f32) -> Self {
        self.max_opacity = max_opacity.clamp(0.0, 1.0);
        self
    }

    /// 设置迎光方向太阳前向散射色与强度
    pub fn with_inscattering(mut self, color: Color, intensity: f32) -> Self {
        let lin = color.to_linear();
        self.inscattering_color = [lin[0], lin[1], lin[2]];
        self.inscattering_intensity = intensity.max(0.0);
        self
    }
}

/// 屏幕空间局部反射（SSR）配置：默认关闭（0 MB 显存、0 渲染耗时），开启后按需懒分配反射通道
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SsrOptions {
    /// 是否启用屏幕空间反射（默认 `false`）
    pub enabled: bool,
    /// 反射叠加强度（默认 `0.85`）
    pub intensity: f32,
    /// 最大光线步进世界距离（默认 `18.0`）
    pub max_distance: f32,
    /// 参与反射的最大表面粗糙度阈值（粗糙度高于此值的哑光面自动跳过，默认 `0.48`）
    pub max_roughness: f32,
    /// 光线穿透命中厚度容差（世界单位，默认 `0.18`）
    pub thickness: f32,
}

impl Default for SsrOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.85,
            max_distance: 18.0,
            max_roughness: 0.48,
            thickness: 0.18,
        }
    }
}

impl SsrOptions {
    /// 快速开启默认参数的屏幕空间反射
    pub fn enabled() -> Self {
        Self { enabled: true, ..Self::default() }
    }

    /// 设置反射强度
    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity.clamp(0.0, 2.0);
        self
    }

    /// 设置最大步进世界距离
    pub fn with_max_distance(mut self, max_distance: f32) -> Self {
        self.max_distance = max_distance.clamp(1.0, 120.0);
        self
    }

    /// 设置参与反射的最大表面粗糙度阈值（`0.04..=0.95`）
    pub fn with_max_roughness(mut self, max_roughness: f32) -> Self {
        self.max_roughness = max_roughness.clamp(0.04, 0.95);
        self
    }

    /// 设置光线命中厚度容差
    pub fn with_thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness.clamp(0.04, 4.0);
        self
    }
}

/// 物理线性 HDR 散景景深（Depth of Field）配置：默认关闭（零额外显存、零采样开销）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DofOptions {
    /// 是否启用景深虚化（默认 `false`）
    pub enabled: bool,
    /// 清晰对焦距离（距相机的世界单位距离，默认 `6.0`）
    pub focus_distance: f32,
    /// 虚拟光圈散景强度（越大景深越浅、虚化过渡越快，默认 `0.45`）
    pub aperture: f32,
    /// 最大圆盘散景模糊半径（像素，默认 `7.0`）
    pub max_blur: f32,
}

impl Default for DofOptions {
    fn default() -> Self {
        Self { enabled: false, focus_distance: 6.0, aperture: 0.45, max_blur: 7.0 }
    }
}

impl DofOptions {
    /// 按对焦距离与光圈散景强度快速开启物理景深
    pub fn new(focus_distance: f32, aperture: f32) -> Self {
        Self {
            enabled: true,
            focus_distance: focus_distance.max(0.2),
            aperture: aperture.clamp(0.01, 4.0),
            max_blur: 7.0,
        }
    }

    /// 设置最大圆盘散景半径（像素）
    pub fn with_max_blur(mut self, max_blur: f32) -> Self {
        self.max_blur = max_blur.clamp(0.0, 24.0);
        self
    }
}

/// 色彩分级与镜头暗角配置（全中性默认值时自动零偏移直通）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorGradingOptions {
    /// 色彩饱和度乘数（`1.0` 中性，`0.0` 黑白，`> 1.0` 鲜艳）
    pub saturation: f32,
    /// 画面对比度乘数（`1.0` 中性）
    pub contrast: f32,
    /// 冷暖色温偏移（`-1.0` 偏冷青，`0.0` 中性，`+1.0` 偏暖金）
    pub temperature: f32,
    /// 镜头边缘柔和暗角强度（`0.0..=1.0`，默认 `0.0` 关闭）
    pub vignette: f32,
}

impl Default for ColorGradingOptions {
    fn default() -> Self {
        Self { saturation: 1.0, contrast: 1.0, temperature: 0.0, vignette: 0.0 }
    }
}

impl ColorGradingOptions {
    /// 设置饱和度
    pub fn with_saturation(mut self, saturation: f32) -> Self {
        self.saturation = saturation.clamp(0.0, 2.5);
        self
    }

    /// 设置对比度
    pub fn with_contrast(mut self, contrast: f32) -> Self {
        self.contrast = contrast.clamp(0.2, 2.5);
        self
    }

    /// 设置冷暖色温偏移（`-1.0..=1.0`）
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = temperature.clamp(-1.0, 1.0);
        self
    }

    /// 设置镜头边缘柔和暗角强度（`0.0..=1.0`）
    pub fn with_vignette(mut self, vignette: f32) -> Self {
        self.vignette = vignette.clamp(0.0, 1.0);
        self
    }
}

/// 光栅视口的混合光追效果配置（试验性；设备支持硬件光线查询时生效，不支持时自动回退到常规光栅实现）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayTracedEffects {
    /// 用光线查询替代级联与局部光阴影图，按光源角直径或半径生成软阴影（默认 `false`）
    pub shadows: bool,
    /// 方向光软阴影角直径（弧度，默认约 `0.53°`；越大半影越柔）
    pub sun_angular_diameter: f32,
    /// 点光源与聚光灯软阴影的光源球半径（世界单位，默认 `0.15`）
    pub local_light_radius: f32,
    /// 用短光线查询替代屏幕空间环境光遮蔽（默认 `false`）
    pub ambient_occlusion: bool,
    /// 光追环境光遮蔽的短光线检测半径（世界单位，默认 `0.8`）
    pub ao_radius: f32,
    /// 光追环境光遮蔽的压暗强度（默认 `1.0`）
    pub ao_intensity: f32,
    /// 用光线查询替代屏幕空间反射（默认 `false`）
    pub reflections: bool,
    /// 参与光追反射的最大表面粗糙度阈值（高于此值退回环境贴图，默认 `0.55`）
    pub reflection_max_roughness: f32,
    /// 光追反射叠加强度（默认 `1.0`）
    pub reflection_intensity: f32,
}

impl Default for RayTracedEffects {
    fn default() -> Self {
        Self {
            shadows: false,
            sun_angular_diameter: 0.53_f32.to_radians(),
            local_light_radius: 0.15,
            ambient_occlusion: false,
            ao_radius: 0.8,
            ao_intensity: 1.0,
            reflections: false,
            reflection_max_roughness: 0.55,
            reflection_intensity: 1.0,
        }
    }
}

impl RayTracedEffects {
    /// 启用全部混合光追效果（软阴影、环境光遮蔽与镜面反射）
    pub fn all() -> Self {
        Self { shadows: true, ambient_occlusion: true, reflections: true, ..Self::default() }
    }

    /// 是否有任意一项混合光追效果开启
    pub fn has_enabled_effects(&self) -> bool {
        self.shadows || self.ambient_occlusion || self.reflections
    }

    /// 开关光追软阴影
    pub fn with_shadows(mut self, enabled: bool) -> Self {
        self.shadows = enabled;
        self
    }

    /// 设置方向光软阴影角直径（弧度，`0.0..=0.5`）
    pub fn with_sun_angular_diameter(mut self, radians: f32) -> Self {
        self.sun_angular_diameter = radians.clamp(0.0, 0.5);
        self
    }

    /// 设置点光源与聚光灯软阴影的光源球半径（世界单位，`0.0..=4.0`）
    pub fn with_local_light_radius(mut self, radius: f32) -> Self {
        self.local_light_radius = radius.clamp(0.0, 4.0);
        self
    }

    /// 开关光追环境光遮蔽
    pub fn with_ambient_occlusion(mut self, enabled: bool) -> Self {
        self.ambient_occlusion = enabled;
        self
    }

    /// 设置光追环境光遮蔽的短光线检测半径（世界单位，`0.05..=20.0`）
    pub fn with_ao_radius(mut self, radius: f32) -> Self {
        self.ao_radius = radius.clamp(0.05, 20.0);
        self
    }

    /// 设置光追环境光遮蔽的压暗强度（`0.0..=4.0`）
    pub fn with_ao_intensity(mut self, intensity: f32) -> Self {
        self.ao_intensity = intensity.clamp(0.0, 4.0);
        self
    }

    /// 开关光追反射
    pub fn with_reflections(mut self, enabled: bool) -> Self {
        self.reflections = enabled;
        self
    }

    /// 设置参与光追反射的最大表面粗糙度阈值（`0.04..=0.95`）
    pub fn with_reflection_max_roughness(mut self, max_roughness: f32) -> Self {
        self.reflection_max_roughness = max_roughness.clamp(0.04, 0.95);
        self
    }

    /// 设置光追反射强度（`0.0..=2.0`）
    pub fn with_reflection_intensity(mut self, intensity: f32) -> Self {
        self.reflection_intensity = intensity.clamp(0.0, 2.0);
        self
    }
}

/// 场景环境光与后处理外观配置
#[derive(Clone, Debug, PartialEq)]
pub struct Environment3D {
    /// 背景呈现模式（默认内置工作棚柔光背景）
    pub backdrop: EnvironmentBackdrop,
    /// 可选自定义 `.hdr` 环境贴图（同时驱动背景与 IBL 漫反射/镜面反射）
    pub hdr: Option<HdrImage>,
    /// 环境光照（IBL）整体强度（默认 `1.0`）
    pub ibl_intensity: f32,
    /// 环境贴图绕 Y 轴旋转角（弧度）
    pub rotation: f32,
    /// 曝光乘数（默认 `1.0`）
    pub exposure: f32,
    /// 色调映射曲线（默认 [`ToneMapping::AgX`]）
    pub tone_mapping: ToneMapping,
    /// HDR 物理辉光配置
    pub bloom: BloomOptions,
    /// 屏幕空间环境光遮蔽配置
    pub ssao: SsaoOptions,
    /// 屏幕空间局部反射配置（默认关闭，开启后按需懒分配）
    pub ssr: SsrOptions,
    /// 混合光追阴影、环境光遮蔽与反射配置（试验性，默认全关；设备不支持光线查询时自动回退到常规光栅实现）
    pub ray_traced: RayTracedEffects,
    /// 线性 HDR 物理景深配置（默认关闭）
    pub dof: DofOptions,
    /// 色彩分级与镜头暗角配置
    pub color_grading: ColorGradingOptions,
    /// 物理距离雾与指数高度大气雾配置
    pub fog: FogOptions,
    /// 背景暗黑/浅色倾向（`Studio` 背景模式下自动跟随主题）
    pub dark_backdrop: bool,
    /// 暗背景工作棚底色（纯中性炭灰，绝不偏蓝）
    pub dark_studio_color: Color,
    /// 浅背景工作棚底色
    pub light_studio_color: Color,
}

impl Default for Environment3D {
    fn default() -> Self {
        Self {
            backdrop: EnvironmentBackdrop::Studio,
            hdr: None,
            ibl_intensity: 1.0,
            rotation: 0.0,
            exposure: 1.0,
            tone_mapping: ToneMapping::AgX,
            bloom: BloomOptions::default(),
            ssao: SsaoOptions::default(),
            ssr: SsrOptions::default(),
            ray_traced: RayTracedEffects::default(),
            dof: DofOptions::default(),
            color_grading: ColorGradingOptions::default(),
            fog: FogOptions::default(),
            dark_backdrop: true,
            dark_studio_color: Color::hex(0x1f1f1f),
            light_studio_color: Color::hex(0xebeef2),
        }
    }
}

/// 方向光（太阳光 / 棚拍主灯），支持 3 级级联软阴影（CSM）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLight {
    /// 光线照射方向（世界空间单位向量，如 `(-0.6, -1.0, -0.5)` 表示从右上方照向原点）
    pub direction: Vec3,
    /// 线性 RGB 光色
    pub color: [f32; 3],
    /// 光照强度（默认 `3.2`）
    pub intensity: f32,
    /// 是否投射级联软阴影
    pub cast_shadows: bool,
    /// 阴影最大覆盖距离（世界单位，默认 `36.0`）
    pub shadow_distance: f32,
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self {
            direction: Vec3::new(-0.55, -1.0, -0.45).normalize_or_zero(),
            color: [1.0, 0.97, 0.93],
            intensity: 3.2,
            cast_shadows: true,
            shadow_distance: 32.0,
        }
    }
}

impl DirectionalLight {
    /// 按 sRGB 颜色与强度构造方向光
    pub fn new(direction: Vec3, color: Color, intensity: f32) -> Self {
        let lin = color.to_linear();
        Self { direction: direction.normalize_or_zero(), color: [lin[0], lin[1], lin[2]], intensity, cast_shadows: true, shadow_distance: 32.0 }
    }
}

/// 点光源（带物理平方反比衰减、最大影响半径与可选 6 面 360° 全向软阴影）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLight {
    /// 世界坐标
    pub position: Vec3,
    /// 线性 RGB 光色
    pub color: [f32; 3],
    /// 发光强度
    pub intensity: f32,
    /// 影响半径（超出后平滑归零）
    pub range: f32,
    /// 是否投射 6 面 360° 全向局部阴影（默认 `false`，开启时占用局部阴影图集 6 槽）
    pub cast_shadows: bool,
}

impl PointLight {
    /// 按位置、颜色、强度与影响半径构造点光源（默认不投射阴影，可链式 `.with_shadows(true)` 开启）
    pub fn new(position: Vec3, color: Color, intensity: f32, range: f32) -> Self {
        let lin = color.to_linear();
        Self { position, color: [lin[0], lin[1], lin[2]], intensity, range: range.max(0.1), cast_shadows: false }
    }

    /// 开关 6 面 360° 全向软阴影
    pub fn with_shadows(mut self, cast_shadows: bool) -> Self {
        self.cast_shadows = cast_shadows;
        self
    }
}

/// 聚光灯（带内外圆锥软边缘衰减与可选透视软阴影）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpotLight {
    /// 世界坐标
    pub position: Vec3,
    /// 照射方向
    pub direction: Vec3,
    /// 线性 RGB 光色
    pub color: [f32; 3],
    /// 发光强度
    pub intensity: f32,
    /// 影响半径
    pub range: f32,
    /// 内圆锥半角（弧度）
    pub inner_angle: f32,
    /// 外圆锥半角（弧度）
    pub outer_angle: f32,
    /// 是否投射透视 PCF 软阴影（默认 `false`，开启时占用局部阴影图集 1 槽）
    pub cast_shadows: bool,
}

impl SpotLight {
    /// 构造聚光灯（默认不投射阴影，可链式 `.with_shadows(true)` 开启）
    pub fn new(position: Vec3, direction: Vec3, color: Color, intensity: f32, range: f32, inner_angle: f32, outer_angle: f32) -> Self {
        let lin = color.to_linear();
        Self {
            position,
            direction: direction.normalize_or_zero(),
            color: [lin[0], lin[1], lin[2]],
            intensity,
            range: range.max(0.1),
            inner_angle: inner_angle.clamp(0.01, std::f32::consts::FRAC_PI_2 - 0.02),
            outer_angle: outer_angle.clamp(inner_angle + 0.01, std::f32::consts::FRAC_PI_2 - 0.01),
            cast_shadows: false,
        }
    }

    /// 开关聚光灯透视软阴影
    pub fn with_shadows(mut self, cast_shadows: bool) -> Self {
        self.cast_shadows = cast_shadows;
        self
    }
}

/// 地面无限抗锯齿参考网格与接触阴影平面配置
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundGrid {
    /// 是否显示无限参考网格与 X/Z 世界轴线
    pub visible: bool,
    /// 网格所在水平高度（默认 `y = 0.0`）
    pub y: f32,
    /// 细网格单元格大小（世界单位，默认 `1.0`）
    pub cell_size: f32,
    /// 网格淡出距离（默认 `28.0`）；相机离网格越高淡出越远（至少离地高度的 6 倍），拉远看全貌时网格不会消失
    pub fade_distance: f32,
    /// 是否在同一平面接收柔和的阴影投影（Shadow Catcher，无实体地板时也能投射干净阴影！）
    pub shadow_catcher: bool,
    /// 接触阴影透明度（`0.0..=1.0`，默认 `0.42`）
    pub shadow_opacity: f32,
}

impl Default for GroundGrid {
    fn default() -> Self {
        Self { visible: true, y: 0.0, cell_size: 1.0, fade_distance: 28.0, shadow_catcher: true, shadow_opacity: 0.52 }
    }
}
