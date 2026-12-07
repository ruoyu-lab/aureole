//! 物理材质（Cook-Torrance PBR + Clearcoat 清漆层 + 贴图槽）与建模/检视着色模式。

use std::sync::Arc;

use aureole::{Color, RgbaImage};

use crate::scene::{ShaderId, TextureId};

/// 材质透明混合模式
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum AlphaMode {
    /// 不透明（默认，写入深度）
    #[default]
    Opaque,
    /// Alpha 裁切（低于阈值的片元丢弃，适合树叶/镂空网格）
    Mask(f32),
    /// 半透明混合（按相机距离由远及近排序绘制）
    Blend,
}

/// 视口全局着色模式（覆盖常规 PBR 展示与专业建模/检视刚需）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ShadingMode {
    /// 完整基于物理渲染（Cook-Torrance PBR + IBL 环境光 + CSM 软阴影 + 清漆层）
    #[default]
    Pbr,
    /// 建模曲面判别着色（MatCap 陶瓷/双色球面映射，极速直观检验曲面曲率与法线连续性）
    MatCap,
    /// 实心 PBR + 屏幕空间抗锯齿网格线框叠加（建模布线检视）
    WireframeOverlay,
    /// 世界空间法线可视化（排查法线翻转与接缝）
    Normals,
    /// X-Ray 菲涅尔透视着色（看穿内部结构与重叠几何体）
    XRay,
}

/// 2D 纹理像素数据（供贴图槽上传到 GPU）
#[derive(Clone, Debug)]
pub struct TextureData {
    /// 像素宽
    pub width: u32,
    /// 像素高
    pub height: u32,
    /// 紧密排列的 RGBA8 字节流（`width * height * 4`）。共享的：复制 `TextureData`、登记进几个场景都不复制像素
    pub rgba: Arc<[u8]>,
    /// 是否按 sRGB 色彩空间采样（基础色/自发光为 `true`，法线/金属度粗糙度/AO 为 `false`）
    pub srgb: bool,
}

impl TextureData {
    /// 构造一张 RGBA8 纹理
    pub fn new(width: u32, height: u32, rgba: impl Into<Arc<[u8]>>, srgb: bool) -> Self {
        Self { width: width.max(1), height: height.max(1), rgba: rgba.into(), srgb }
    }

    /// 从编码后的图片字节流（PNG / JPEG / WebP 等）解码生成 2D 纹理（零外部依赖，直接复用框架解码器）
    pub fn from_encoded(bytes: &[u8], srgb: bool) -> Result<Self, String> {
        let img = RgbaImage::from_encoded(bytes)?;
        Ok(Self { width: img.width.max(1), height: img.height.max(1), rgba: img.pixels, srgb })
    }

    /// 生成一张程序化棋盘格贴图（便于校验 UV 展开、缩放比例与双线性过滤）
    pub fn checker(size: u32, tiles: u32, a: Color, b: Color) -> Self {
        let size = size.max(8);
        let tiles = tiles.max(1);
        let cell = (size / tiles).max(1);
        let mut rgba = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                let c = if ((x / cell) + (y / cell)).is_multiple_of(2) { a } else { b };
                rgba.extend_from_slice(&c.0);
            }
        }
        Self { width: size, height: size, rgba: rgba.into(), srgb: true }
    }
}

/// 把 `Color`（sRGB 0..255）精确转为线性光强 RGBA `[f32; 4]`
pub fn color_to_linear_rgba(c: Color) -> [f32; 4] {
    let to_lin = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    [to_lin(c.0[0]), to_lin(c.0[1]), to_lin(c.0[2]), f32::from(c.0[3]) / 255.0]
}

/// 标准物理材质定义（金属度/粗糙度工作流 + 清漆层 + 完整贴图槽）
#[derive(Clone, Debug, PartialEq)]
pub struct Material3D {
    /// 基础反照率（线性 RGBA）
    pub base_color: [f32; 4],
    /// 金属度（`0.0` 绝缘体 → `1.0` 纯金属）
    pub metallic: f32,
    /// 感知粗糙度（`0.04` 镜面 → `1.0` 全漫反射）
    pub roughness: f32,
    /// 反射率基准（默认 `0.5`，对应标准绝缘体 F0 = 4%）
    pub reflectance: f32,
    /// 清漆层强度（`0.0..=1.0`，汽车漆/釉面陶瓷双层高光）
    pub clearcoat: f32,
    /// 清漆层粗糙度（`0.04..=1.0`）
    pub clearcoat_roughness: f32,
    /// 自发光颜色与亮度（线性 HDR RGB，可大于 `1.0`）
    pub emissive: [f32; 3],
    /// 基础色贴图（可选，与 `base_color` 相乘）
    pub base_color_texture: Option<TextureId>,
    /// 金属度-粗糙度贴图（可选：G 通道为粗糙度、B 通道为金属度，兼容 glTF 2.0 约定）
    pub metallic_roughness_texture: Option<TextureId>,
    /// 切线空间法线贴图（可选）
    pub normal_texture: Option<TextureId>,
    /// 法线贴图强度（默认 `1.0`）
    pub normal_scale: f32,
    /// 环境光遮蔽贴图（可选，按 glTF 2.0 约定读取 R 通道，降低凹陷缝隙环境光）
    pub occlusion_texture: Option<TextureId>,
    /// 环境光遮蔽贴图强度（`0.0..=1.0`，默认 `1.0`）
    pub occlusion_strength: f32,
    /// 自发光贴图（可选，sRGB 编码，与 `emissive` 逐分量相乘）
    pub emissive_texture: Option<TextureId>,
    /// 贴图 UV 缩放（平铺重复次数，默认 `[1.0, 1.0]`）
    pub uv_scale: [f32; 2],
    /// 贴图 UV 偏移（默认 `[0.0, 0.0]`）
    pub uv_offset: [f32; 2],
    /// 贴图 UV 旋转弧度（绕原点，兼容 `KHR_texture_transform`，默认 `0.0`）
    pub uv_rotation: f32,
    /// 物理透射率（`0.0..=1.0`，`> 0` 时启用屏幕空间玻璃折射透射与能量守恒菲涅尔反射）
    pub transmission: f32,
    /// 折射率 IOR（默认 `1.5` 对应光学玻璃；水 `1.333`，钻石 `2.417`）
    pub ior: f32,
    /// 透明体积厚度参考（控制折射偏移幅度与体积色彩吸收，默认 `0.5`）
    pub thickness: f32,
    /// 透过介质时的线性体积吸收着色（默认纯白 `[1.0, 1.0, 1.0]` 清透无色）
    pub attenuation_color: [f32; 3],
    /// 透明模式
    pub alpha_mode: AlphaMode,
    /// 是否关闭背面剔除（双面绘制）
    pub double_sided: bool,
    /// 无光照纯色模式（适合辅助线/UI 标记）
    pub unlit: bool,
    /// 自定义着色器（[`crate::Scene3D::add_shader`]，写法见 [`crate::shader`]）；`None` 是标准着色
    pub shader: Option<ShaderId>,
    /// 给自定义着色器的四组参数（着色器里是 `input.params[0]` 到 `input.params[3]`），比如色带两端的颜色、阈值、动画快慢
    pub params: [[f32; 4]; 4],
    /// 给自定义着色器自己采样的两张贴图（着色器里是 `shader_tex0`、`shader_tex1`），比如色带、噪声图
    pub shader_textures: [Option<TextureId>; 2],
}

impl Default for Material3D {
    fn default() -> Self {
        Self::standard(Color::hex(0xd8dde6))
    }
}

impl Material3D {
    /// 默认光滑塑料/中性材质
    pub fn standard(color: Color) -> Self {
        Self {
            base_color: color_to_linear_rgba(color),
            metallic: 0.0,
            roughness: 0.42,
            reflectance: 0.5,
            clearcoat: 0.0,
            clearcoat_roughness: 0.1,
            emissive: [0.0, 0.0, 0.0],
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
            uv_scale: [1.0, 1.0],
            uv_offset: [0.0, 0.0],
            uv_rotation: 0.0,
            transmission: 0.0,
            ior: 1.5,
            thickness: 0.5,
            attenuation_color: [1.0, 1.0, 1.0],
            alpha_mode: AlphaMode::Opaque,
            double_sided: false,
            unlit: false,
            shader: None,
            params: [[0.0; 4]; 4],
            shader_textures: [None; 2],
        }
    }

    /// 金属预设（金/银/钛/拉丝铝等）
    pub fn metal(color: Color, roughness: f32) -> Self {
        Self::standard(color).with_metallic(1.0).with_roughness(roughness)
    }

    /// 汽车清漆 / 釉面陶瓷预设（底层色彩/金属 + 表层高光泽透明清漆）
    pub fn clearcoat_paint(color: Color, metallic: f32, roughness: f32) -> Self {
        Self::standard(color)
            .with_metallic(metallic)
            .with_roughness(roughness)
            .with_clearcoat(1.0, 0.06)
    }

    /// 光学玻璃 / 磨砂水晶预设（支持物理折射率 IOR、屏幕空间折射背景变形、菲涅尔反射与体积着色）
    pub fn glass(tint: Color, roughness: f32, ior: f32) -> Self {
        let lin = color_to_linear_rgba(tint);
        Self::standard(Color::WHITE)
            .with_roughness(roughness)
            .with_transmission(0.96, ior, 0.85)
            .with_attenuation_linear([lin[0], lin[1], lin[2]])
            .with_clearcoat(0.65, roughness.min(0.12))
    }

    /// 自发光预设（支持 HDR 强度 > 1.0，开启 Bloom 后自然泛起物理柔光）
    pub fn emissive(color: Color, intensity: f32) -> Self {
        let lin = color_to_linear_rgba(color);
        Self::standard(color).with_emissive([lin[0] * intensity, lin[1] * intensity, lin[2] * intensity])
    }

    /// 设置基础色
    pub fn with_color(mut self, color: Color) -> Self {
        self.base_color = color_to_linear_rgba(color);
        self
    }

    /// 设置线性基础色
    pub fn with_linear_color(mut self, rgba: [f32; 4]) -> Self {
        self.base_color = rgba;
        self
    }

    /// 设置金属度
    pub fn with_metallic(mut self, metallic: f32) -> Self {
        self.metallic = metallic.clamp(0.0, 1.0);
        self
    }

    /// 设置粗糙度
    pub fn with_roughness(mut self, roughness: f32) -> Self {
        self.roughness = roughness.clamp(0.04, 1.0);
        self
    }

    /// 设置清漆层强度与粗糙度
    pub fn with_clearcoat(mut self, strength: f32, roughness: f32) -> Self {
        self.clearcoat = strength.clamp(0.0, 1.0);
        self.clearcoat_roughness = roughness.clamp(0.04, 1.0);
        self
    }

    /// 设置自发光线性 RGB
    pub fn with_emissive(mut self, emissive: [f32; 3]) -> Self {
        self.emissive = emissive;
        self
    }

    /// 绑定基础色贴图
    pub fn with_base_color_texture(mut self, tex: TextureId) -> Self {
        self.base_color_texture = Some(tex);
        self
    }

    /// 绑定金属度/粗糙度贴图
    pub fn with_metallic_roughness_texture(mut self, tex: TextureId) -> Self {
        self.metallic_roughness_texture = Some(tex);
        self
    }

    /// 绑定法线贴图
    pub fn with_normal_texture(mut self, tex: TextureId, scale: f32) -> Self {
        self.normal_texture = Some(tex);
        self.normal_scale = scale;
        self
    }

    /// 设置透明模式
    pub fn with_alpha_mode(mut self, mode: AlphaMode) -> Self {
        self.alpha_mode = mode;
        self
    }

    /// 绑定环境光遮蔽贴图与遮蔽强度
    pub fn with_occlusion_texture(mut self, tex: TextureId, strength: f32) -> Self {
        self.occlusion_texture = Some(tex);
        self.occlusion_strength = strength.clamp(0.0, 1.0);
        self
    }

    /// 绑定自发光贴图（若当前 `emissive` 全零则自动设为 `[1.0, 1.0, 1.0]` 使其直接点亮）
    pub fn with_emissive_texture(mut self, tex: TextureId) -> Self {
        self.emissive_texture = Some(tex);
        if self.emissive == [0.0, 0.0, 0.0] {
            self.emissive = [1.0, 1.0, 1.0];
        }
        self
    }

    /// 设置贴图 UV 缩放、偏移与旋转弧度（兼容 `KHR_texture_transform`）
    pub fn with_uv_transform(mut self, scale: [f32; 2], offset: [f32; 2], rotation: f32) -> Self {
        self.uv_scale = scale;
        self.uv_offset = offset;
        self.uv_rotation = rotation;
        self
    }

    /// 快捷设置贴图 UV 平铺缩放倍数
    pub fn with_uv_scale(mut self, scale: [f32; 2]) -> Self {
        self.uv_scale = scale;
        self
    }

    /// 设置物理透射率、折射率 IOR 与体积厚度
    pub fn with_transmission(mut self, transmission: f32, ior: f32, thickness: f32) -> Self {
        self.transmission = transmission.clamp(0.0, 1.0);
        self.ior = ior.clamp(1.0, 2.8);
        self.thickness = thickness.clamp(0.0, 10.0);
        self
    }

    /// 设置透过介质的吸收色彩（sRGB）
    pub fn with_attenuation_color(mut self, color: Color) -> Self {
        let lin = color_to_linear_rgba(color);
        self.attenuation_color = [lin[0], lin[1], lin[2]];
        self
    }

    /// 设置透过介质的线性吸收色彩
    pub fn with_attenuation_linear(mut self, rgb: [f32; 3]) -> Self {
        self.attenuation_color = rgb;
        self
    }

    /// 设置是否双面绘制
    pub fn with_double_sided(mut self, double_sided: bool) -> Self {
        self.double_sided = double_sided;
        self
    }

    /// 套上自定义着色器（[`crate::Scene3D::add_shader`]）
    pub fn with_shader(mut self, shader: ShaderId) -> Self {
        self.shader = Some(shader);
        self
    }

    /// 设第 `slot` 组自定义着色器参数（`0..4`，着色器里是 `input.params[slot]`；超出的不设）
    pub fn with_param(mut self, slot: usize, value: [f32; 4]) -> Self {
        if let Some(p) = self.params.get_mut(slot) {
            *p = value;
        }
        self
    }

    /// 绑第 `slot` 张给自定义着色器采样的贴图（`0..2`，着色器里是 `shader_tex0` / `shader_tex1`；超出的不绑）
    pub fn with_shader_texture(mut self, slot: usize, tex: TextureId) -> Self {
        if let Some(t) = self.shader_textures.get_mut(slot) {
            *t = Some(tex);
        }
        self
    }
}
