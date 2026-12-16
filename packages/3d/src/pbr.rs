//! 物理材质（Cook-Torrance PBR + Clearcoat 清漆层 + 贴图槽）与建模/检视着色模式。

pub(crate) const BRDF_WGSL: &str = include_str!("brdf.wgsl");

use std::path::Path;
use std::sync::Arc;

use aureole::{Color, RgbaImage};

use crate::ktx2::{self, CompressedFormat, CompressedTexturePayload};
use crate::scene::{ShaderId, TextureId};
use crate::streaming::TextureFileSource;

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

/// 2D 纹理像素数据（供贴图槽上传到 GPU，支持普通 RGBA8 像素与 KTX2 预压缩纹理）
///
/// 预压缩纹理（BC1–7、ASTC、ETC2）在 GPU 设备支持对应特性（`TEXTURE_COMPRESSION_BC` /
/// `TEXTURE_COMPRESSION_ASTC` / `TEXTURE_COMPRESSION_ETC2`）时直接上传压缩块数据；
/// 核心目前默认未请求压缩纹理特性，应用可通过后续的 `gpu_requirements` 请求；
/// 未开启 BC 压缩特性时，BC1–5 与 BC7 会自动在 CPU 解码为 RGBA8、BC6H 自动解码为浮点后上传。
#[derive(Clone, Debug)]
pub struct TextureData {
    /// 像素宽
    pub width: u32,
    /// 像素高
    pub height: u32,
    /// 紧密排列的 RGBA8 字节流（`width * height * 4`；KTX2 预压缩纹理此处为空切片，数据存于内部压缩载荷）。
    /// 共享的：复制 `TextureData`、登记进几个场景都不复制像素
    pub rgba: Arc<[u8]>,
    /// 是否按 sRGB 色彩空间采样（基础色/自发光为 `true`，法线/金属度粗糙度/AO 为 `false`）
    pub srgb: bool,
    /// KTX2 预压缩纹理载荷（包含格式与各级多级纹理压缩块）
    pub(crate) compressed: Option<CompressedTexturePayload>,
    /// 可重新读取的外部文件数据源（代码构建的贴图为 `None`，显存预算紧张时不降级）
    pub(crate) source: Option<Arc<TextureFileSource>>,
}

impl TextureData {
    /// 构造一张 RGBA8 纹理（代码构建，保留 CPU 副本、显存预算下不降级）
    pub fn new(width: u32, height: u32, rgba: impl Into<Arc<[u8]>>, srgb: bool) -> Self {
        Self { width: width.max(1), height: height.max(1), rgba: rgba.into(), srgb, compressed: None, source: None }
    }

    /// 从编码后的图片字节流（PNG / JPEG / WebP 或 KTX2 预压缩纹理）解码或解析生成 2D 纹理（零外部依赖）
    pub fn from_encoded(bytes: &[u8], srgb: bool) -> Result<Self, String> {
        if ktx2::is_ktx2(bytes) {
            return Self::from_ktx2(bytes);
        }
        let img = RgbaImage::from_encoded(bytes)?;
        Ok(Self {
            width: img.width.max(1),
            height: img.height.max(1),
            rgba: img.pixels,
            srgb,
            compressed: None,
            source: None,
        })
    }

    /// 从磁盘图片文件（PNG / JPEG / WebP / KTX2）加载 2D 纹理并记住文件路径，支持显存预算降级与按需后台重载
    pub fn from_file(path: impl AsRef<Path>, srgb: bool) -> Result<Self, String> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|e| format!("读取贴图 `{}` 失败：{e}", path.display()))?;
        let mut tex = Self::from_encoded(&bytes, srgb)?;
        tex.source = Some(Arc::new(TextureFileSource::File { path: path.to_path_buf(), srgb: tex.srgb }));
        Ok(tex)
    }

    /// 从磁盘文件的精确字节切片加载 2D 纹理并记住路径与偏移（适合打包资源或 `.glb` 内嵌贴图流式重载）
    pub fn from_file_slice(path: impl AsRef<Path>, offset: u64, len: usize, srgb: bool) -> Result<Self, String> {
        let path = path.as_ref();
        let src = TextureFileSource::FileSlice { path: path.to_path_buf(), offset, len, srgb };
        src.reload()
    }

    /// 从 KTX2 容器字节流解析预先压缩的 BC1–7、ASTC、ETC2/EAC 2D 纹理（支持多级纹理，不支持超压缩转码）
    pub fn from_ktx2(bytes: &[u8]) -> Result<Self, String> {
        let (width, height, payload) = ktx2::parse_ktx2(bytes)?;
        let srgb = payload.format.is_srgb();
        Ok(Self { width, height, rgba: Arc::from([]), srgb, compressed: Some(payload), source: None })
    }

    /// 从磁盘上的 `.ktx2` 文件加载预压缩纹理（记住文件路径以支持流式预算重载）
    pub fn from_ktx2_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|e| format!("读取 `{}` 失败：{e}", path.display()))?;
        let mut tex = Self::from_ktx2(&bytes)?;
        tex.source = Some(Arc::new(TextureFileSource::File { path: path.to_path_buf(), srgb: tex.srgb }));
        Ok(tex)
    }

    /// 若为 KTX2 预压缩纹理，返回其压缩格式；普通 RGBA8 纹理返回 `None`
    pub fn compressed_format(&self) -> Option<CompressedFormat> {
        self.compressed.as_ref().map(|c| c.format)
    }

    /// 贴图携带的多级纹理层数（普通 RGBA8 纹理在 GPU 上自动生成完整层级，此处返回 `1`）
    pub fn mip_level_count(&self) -> u32 {
        self.compressed.as_ref().map_or(1, |c| c.mips.len().max(1) as u32)
    }

    /// 当前 CPU 侧像素/压缩块载荷大约占用的字节数
    pub fn cpu_byte_size(&self) -> u64 {
        let comp = self.compressed.as_ref().map_or(0, CompressedTexturePayload::byte_len);
        (self.rgba.len() as u64) + comp
    }

    /// 在 CPU 上将第 0 级贴图解码为普通 RGBA8 [`TextureData`]（支持 BC1–BC5 与 BC7；普通 RGBA8 直接返回副本）
    pub fn decode_to_rgba8(&self) -> Result<Self, String> {
        let Some(comp) = &self.compressed else {
            return Ok(self.clone());
        };
        let level0 = comp.mips.first().ok_or_else(|| "压缩纹理缺少第 0 级数据".to_owned())?;
        let rgba = ktx2::decode_bc_level_rgba8(comp.format, self.width, self.height, level0)?;
        Ok(Self::new(self.width, self.height, rgba, self.srgb))
    }

    /// 在 CPU 上将 BC6H 浮点压缩纹理第 0 级解码为线性浮点 RGBA 数组 `[f32; 4]`（长度 `width * height`）
    pub fn decode_bc6h_to_rgba_f32(&self) -> Result<Vec<[f32; 4]>, String> {
        let Some(comp) = &self.compressed else {
            return Err("当前纹理不是 BC6H 压缩纹理".to_owned());
        };
        let level0 = comp.mips.first().ok_or_else(|| "BC6H 压缩纹理缺少第 0 级数据".to_owned())?;
        ktx2::decode_bc6h_level_rgba_f32(comp.format, self.width, self.height, level0)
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
        Self { width: size, height: size, rgba: rgba.into(), srgb: true, compressed: None, source: None }
    }
}

/// 材质内部均匀参与介质（体积散射与吸收）参数，供路径追踪使用。
///
/// 网格表面作为均匀介质的边界容器：光线进入后按 `density`（消光系数，单位：米⁻¹）做自由程采样，
/// 每次散射按 `scattering_color`（单次散射反照率，吸收比例为 `1 - scattering_color`）保留能量，
/// 散射方向服从 Henyey–Greenstein 相函数（各向异性系数 `anisotropy`）。
/// 未开启透射（`transmission == 0`）时网格表面作为无反射的纯体积边界；同时开启透射时先在表面做折射/反射，再于内部做体积散射。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeOptions {
    /// 均匀介质消光密度（单位：米⁻¹；`<= 0.0` 表示无体积散射）
    pub density: f32,
    /// 单次散射反照率（线性 RGB，各分量在 `0.0..=1.0`，吸收比例为 `1 - scattering_color`）
    pub scattering_color: [f32; 3],
    /// Henyey–Greenstein 相函数各向异性系数（`-0.99..=0.99`：`0` 各向同性，正值偏前向散射，负值偏后向散射）
    pub anisotropy: f32,
}

impl Default for VolumeOptions {
    fn default() -> Self {
        Self { density: 1.0, scattering_color: [0.85, 0.85, 0.85], anisotropy: 0.0 }
    }
}

impl VolumeOptions {
    /// 按 sRGB 散射色、消光密度与各向异性系数构造均匀体积介质参数
    pub fn new(density: f32, color: Color, anisotropy: f32) -> Self {
        let lin = color.to_linear();
        Self::linear(density, [lin[0], lin[1], lin[2]], anisotropy)
    }

    /// 按线性 RGB 单次散射反照率、消光密度与各向异性系数构造均匀体积介质参数
    pub fn linear(density: f32, scattering_color: [f32; 3], anisotropy: f32) -> Self {
        Self {
            density: density.max(0.0),
            scattering_color: [
                scattering_color[0].clamp(0.0, 1.0),
                scattering_color[1].clamp(0.0, 1.0),
                scattering_color[2].clamp(0.0, 1.0),
            ],
            anisotropy: anisotropy.clamp(-0.99, 0.99),
        }
    }
}

/// 随机游走次表面散射参数，供路径追踪使用（适合玉石、蜡、大理石、皮肤等半透明材质）。
///
/// 光线穿过表面后在网格内部按各通道平均自由程 `color * radius`（单位：米）做随机游走，
/// 直到从同一网格表面出射并在出射点做漫反射着色。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubsurfaceOptions {
    /// 各通道平均自由程的颜色权重（线性 RGB，各分量在 `0.0..=1.0`，越大表示该波段穿透越深）
    pub color: [f32; 3],
    /// 平均自由程基准半径（单位：米；`<= 0.0` 时不触发次表面散射）
    pub radius: f32,
}

impl Default for SubsurfaceOptions {
    fn default() -> Self {
        Self { color: [1.0, 0.8, 0.6], radius: 0.05 }
    }
}

impl SubsurfaceOptions {
    /// 按 sRGB 平均自由程颜色与基准半径（米）构造次表面散射参数
    pub fn new(color: Color, radius: f32) -> Self {
        let lin = color.to_linear();
        Self::linear([lin[0], lin[1], lin[2]], radius)
    }

    /// 按线性 RGB 平均自由程颜色权重与基准半径（米）构造次表面散射参数
    pub fn linear(color: [f32; 3], radius: f32) -> Self {
        Self {
            color: [color[0].clamp(0.0, 1.0), color[1].clamp(0.0, 1.0), color[2].clamp(0.0, 1.0)],
            radius: radius.max(0.0),
        }
    }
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
    /// 贴图平分成几列、几行（默认 `[1, 1]`，整张）：网格的 UV 铺满其中一块，哪一块由实例决定（[`crate::InstanceData::tile`]）
    pub tile_grid: [u16; 2],
    /// 像素画贴图：放大时像素保持硬边，不平滑（默认 `false`）。缩小时照常用细节层级过滤
    pub pixelated: bool,
    /// 物理透射率（`0.0..=1.0`，`> 0` 时启用屏幕空间玻璃折射透射与能量守恒菲涅尔反射）
    pub transmission: f32,
    /// 折射率 IOR（默认 `1.5` 对应光学玻璃；水 `1.333`，钻石 `2.417`）
    pub ior: f32,
    /// 透明体积厚度参考（控制折射偏移幅度与体积色彩吸收，默认 `0.5`）
    pub thickness: f32,
    /// 透过介质时的线性体积吸收着色（默认纯白 `[1.0, 1.0, 1.0]` 清透无色）
    pub attenuation_color: [f32; 3],
    /// 网格内部均匀体积散射与吸收配置（路径追踪生效，默认 `None` 表示无内部体积介质）
    pub volume: Option<VolumeOptions>,
    /// 随机游走次表面散射配置（路径追踪生效，默认 `None` 表示普通表面漫反射）
    pub subsurface: Option<SubsurfaceOptions>,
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
    /// 不受光照和阴影影响，原样显示颜色和贴图：平面的精灵、图块、标记。
    /// 环境的色调映射也会改颜色，要和原图一模一样时关掉它（[`crate::ToneMapping::None`]）
    pub fn unlit(color: Color) -> Self {
        Self { unlit: true, ..Self::standard(color) }
    }

    /// 默认光滑塑料/中性材质
    pub fn standard(color: Color) -> Self {
        Self {
            base_color: color.to_linear(),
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
            tile_grid: [1, 1],
            pixelated: false,
            transmission: 0.0,
            ior: 1.5,
            thickness: 0.5,
            attenuation_color: [1.0, 1.0, 1.0],
            volume: None,
            subsurface: None,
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
        let lin = tint.to_linear();
        Self::standard(Color::WHITE)
            .with_roughness(roughness)
            .with_transmission(0.96, ior, 0.85)
            .with_attenuation_linear([lin[0], lin[1], lin[2]])
            .with_clearcoat(0.65, roughness.min(0.12))
    }

    /// 自发光预设（支持 HDR 强度 > 1.0，开启 Bloom 后自然泛起物理柔光）
    pub fn emissive(color: Color, intensity: f32) -> Self {
        let lin = color.to_linear();
        Self::standard(color).with_emissive([lin[0] * intensity, lin[1] * intensity, lin[2] * intensity])
    }

    /// 设置基础色
    pub fn with_color(mut self, color: Color) -> Self {
        self.base_color = color.to_linear();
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

    /// 贴图平分成 `columns` 列、`rows` 行（精灵图、图块集）：每个实例用其中一块（[`crate::InstanceData::with_tile`]），
    /// 几千个不同图块的实例还是一次绘制。采样夹在自己那一块里，`uv_scale`、`uv_offset` 在块里面起作用
    pub fn with_tile_grid(mut self, columns: u16, rows: u16) -> Self {
        self.tile_grid = [columns.clamp(1, 4095), rows.clamp(1, 4095)];
        self
    }

    /// 像素画贴图：放大时像素保持硬边，见 [`Self::pixelated`]
    pub fn with_pixelated(mut self, pixelated: bool) -> Self {
        self.pixelated = pixelated;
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
        let lin = color.to_linear();
        self.attenuation_color = [lin[0], lin[1], lin[2]];
        self
    }

    /// 设置透过介质的线性吸收色彩
    pub fn with_attenuation_linear(mut self, rgb: [f32; 3]) -> Self {
        self.attenuation_color = rgb;
        self
    }

    /// 设置网格内部均匀体积散射与吸收介质（路径追踪生效）
    pub fn with_volume(mut self, volume: VolumeOptions) -> Self {
        self.volume = Some(volume);
        self
    }

    /// 设置随机游走次表面散射参数（路径追踪生效）
    pub fn with_subsurface(mut self, subsurface: SubsurfaceOptions) -> Self {
        self.subsurface = Some(subsurface);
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
