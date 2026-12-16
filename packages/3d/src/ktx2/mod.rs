//! KTX2 压缩纹理容器解析与 BC1–BC7 CPU 解码退路（零第三方依赖）。
//!
//! - 支持解析 Khronos KTX 2.0 容器文件头与多级纹理索引，识别预先压缩的 BC1–BC7、ASTC、ETC2/EAC 格式；
//! - 不支持需要转码的超压缩方案（BasisLZ / Zstandard / ZLIB 等）及 `vkFormat == 0` 的未指定格式，遇到时返回明确错误说明；
//! - 当 GPU 设备开启了对应压缩格式特性（`TEXTURE_COMPRESSION_BC` / `TEXTURE_COMPRESSION_ASTC` / `TEXTURE_COMPRESSION_ETC2`）时
//!   直接上传压缩块数据；核心尚未默认请求这些特性，应用可通过后续的 `gpu_requirements` 显式请求；
//! - 设备未开启 BC 压缩特性时，自动在 CPU 端解码 BC1–BC5、BC7 为 RGBA8、解码 BC6H 为半精度浮点 `Rgba16Float` 后上传。

pub(crate) mod bc;
pub(crate) mod bc6h;
pub(crate) mod bc7;

use std::sync::Arc;

use aureole::gpu::wgpu;

/// KTX2 文件固定 12 字节标识魔数
pub const KTX2_IDENTIFIER: [u8; 12] = [0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A];

/// 单个维度最大允许像素数（防恶意文件头声明极大尺寸）
const MAX_KTX2_DIM: u32 = 16384;
/// 最多允许的多级纹理层数
const MAX_KTX2_LEVELS: u32 = 16;

/// ASTC 压缩块尺寸
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AstcBlockSize {
    /// 4×4 像素块
    B4x4,
    /// 5×4 像素块
    B5x4,
    /// 5×5 像素块
    B5x5,
    /// 6×5 像素块
    B6x5,
    /// 6×6 像素块
    B6x6,
    /// 8×5 像素块
    B8x5,
    /// 8×6 像素块
    B8x6,
    /// 8×8 像素块
    B8x8,
    /// 10×5 像素块
    B10x5,
    /// 10×6 像素块
    B10x6,
    /// 10×8 像素块
    B10x8,
    /// 10×10 像素块
    B10x10,
    /// 12×10 像素块
    B12x10,
    /// 12×12 像素块
    B12x12,
}

impl AstcBlockSize {
    /// 返回块宽高 `(block_width, block_height)`
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::B4x4 => (4, 4),
            Self::B5x4 => (5, 4),
            Self::B5x5 => (5, 5),
            Self::B6x5 => (6, 5),
            Self::B6x6 => (6, 6),
            Self::B8x5 => (8, 5),
            Self::B8x6 => (8, 6),
            Self::B8x8 => (8, 8),
            Self::B10x5 => (10, 5),
            Self::B10x6 => (10, 6),
            Self::B10x8 => (10, 8),
            Self::B10x10 => (10, 10),
            Self::B12x10 => (12, 10),
            Self::B12x12 => (12, 12),
        }
    }

    pub(crate) const fn to_wgpu(self) -> wgpu::AstcBlock {
        match self {
            Self::B4x4 => wgpu::AstcBlock::B4x4,
            Self::B5x4 => wgpu::AstcBlock::B5x4,
            Self::B5x5 => wgpu::AstcBlock::B5x5,
            Self::B6x5 => wgpu::AstcBlock::B6x5,
            Self::B6x6 => wgpu::AstcBlock::B6x6,
            Self::B8x5 => wgpu::AstcBlock::B8x5,
            Self::B8x6 => wgpu::AstcBlock::B8x6,
            Self::B8x8 => wgpu::AstcBlock::B8x8,
            Self::B10x5 => wgpu::AstcBlock::B10x5,
            Self::B10x6 => wgpu::AstcBlock::B10x6,
            Self::B10x8 => wgpu::AstcBlock::B10x8,
            Self::B10x10 => wgpu::AstcBlock::B10x10,
            Self::B12x10 => wgpu::AstcBlock::B12x10,
            Self::B12x12 => wgpu::AstcBlock::B12x12,
        }
    }
}

/// 支持的预压缩纹理块格式（BC1–BC7、ETC2/EAC、ASTC）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CompressedFormat {
    /// BC1（RGBA 线性）
    Bc1RgbaUnorm,
    /// BC1（RGBA sRGB）
    Bc1RgbaUnormSrgb,
    /// BC2（RGBA 线性）
    Bc2RgbaUnorm,
    /// BC2（RGBA sRGB）
    Bc2RgbaUnormSrgb,
    /// BC3（RGBA 线性）
    Bc3RgbaUnorm,
    /// BC3（RGBA sRGB）
    Bc3RgbaUnormSrgb,
    /// BC4（单通道无符号）
    Bc4RUnorm,
    /// BC4（单通道有符号）
    Bc4RSnorm,
    /// BC5（双通道无符号）
    Bc5RgUnorm,
    /// BC5（双通道有符号）
    Bc5RgSnorm,
    /// BC6H（无符号浮点 HDR）
    Bc6hRgbUfloat,
    /// BC6H（有符号浮点 HDR）
    Bc6hRgbFloat,
    /// BC7（高质量 RGBA 线性）
    Bc7RgbaUnorm,
    /// BC7（高质量 RGBA sRGB）
    Bc7RgbaUnormSrgb,
    /// ETC2 RGB8 线性
    Etc2Rgb8Unorm,
    /// ETC2 RGB8 sRGB
    Etc2Rgb8UnormSrgb,
    /// ETC2 RGB8A1 线性
    Etc2Rgb8A1Unorm,
    /// ETC2 RGB8A1 sRGB
    Etc2Rgb8A1UnormSrgb,
    /// ETC2 RGBA8 线性
    Etc2Rgba8Unorm,
    /// ETC2 RGBA8 sRGB
    Etc2Rgba8UnormSrgb,
    /// EAC R11 无符号
    EacR11Unorm,
    /// EAC R11 有符号
    EacR11Snorm,
    /// EAC RG11 无符号
    EacRg11Unorm,
    /// EAC RG11 有符号
    EacRg11Snorm,
    /// ASTC 块格式（可选 sRGB）
    Astc {
        /// 块尺寸
        block: AstcBlockSize,
        /// 是否 sRGB
        srgb: bool,
    },
}

impl CompressedFormat {
    /// 是否按 sRGB 色彩空间采样
    pub const fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Bc1RgbaUnormSrgb
                | Self::Bc2RgbaUnormSrgb
                | Self::Bc3RgbaUnormSrgb
                | Self::Bc7RgbaUnormSrgb
                | Self::Etc2Rgb8UnormSrgb
                | Self::Etc2Rgb8A1UnormSrgb
                | Self::Etc2Rgba8UnormSrgb
                | Self::Astc { srgb: true, .. }
        )
    }

    /// 块像素宽高 `(block_w, block_h)`
    pub const fn block_dimensions(self) -> (u32, u32) {
        match self {
            Self::Astc { block, .. } => block.dimensions(),
            _ => (4, 4),
        }
    }

    /// 单个压缩块的字节数（8 或 16 字节）
    pub const fn block_byte_size(self) -> u32 {
        match self {
            Self::Bc1RgbaUnorm
            | Self::Bc1RgbaUnormSrgb
            | Self::Bc4RUnorm
            | Self::Bc4RSnorm
            | Self::Etc2Rgb8Unorm
            | Self::Etc2Rgb8UnormSrgb
            | Self::Etc2Rgb8A1Unorm
            | Self::Etc2Rgb8A1UnormSrgb
            | Self::EacR11Unorm
            | Self::EacR11Snorm => 8,
            _ => 16,
        }
    }

    /// 对应的 `wgpu::TextureFormat`
    pub const fn to_wgpu_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Bc1RgbaUnorm => wgpu::TextureFormat::Bc1RgbaUnorm,
            Self::Bc1RgbaUnormSrgb => wgpu::TextureFormat::Bc1RgbaUnormSrgb,
            Self::Bc2RgbaUnorm => wgpu::TextureFormat::Bc2RgbaUnorm,
            Self::Bc2RgbaUnormSrgb => wgpu::TextureFormat::Bc2RgbaUnormSrgb,
            Self::Bc3RgbaUnorm => wgpu::TextureFormat::Bc3RgbaUnorm,
            Self::Bc3RgbaUnormSrgb => wgpu::TextureFormat::Bc3RgbaUnormSrgb,
            Self::Bc4RUnorm => wgpu::TextureFormat::Bc4RUnorm,
            Self::Bc4RSnorm => wgpu::TextureFormat::Bc4RSnorm,
            Self::Bc5RgUnorm => wgpu::TextureFormat::Bc5RgUnorm,
            Self::Bc5RgSnorm => wgpu::TextureFormat::Bc5RgSnorm,
            Self::Bc6hRgbUfloat => wgpu::TextureFormat::Bc6hRgbUfloat,
            Self::Bc6hRgbFloat => wgpu::TextureFormat::Bc6hRgbFloat,
            Self::Bc7RgbaUnorm => wgpu::TextureFormat::Bc7RgbaUnorm,
            Self::Bc7RgbaUnormSrgb => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
            Self::Etc2Rgb8Unorm => wgpu::TextureFormat::Etc2Rgb8Unorm,
            Self::Etc2Rgb8UnormSrgb => wgpu::TextureFormat::Etc2Rgb8UnormSrgb,
            Self::Etc2Rgb8A1Unorm => wgpu::TextureFormat::Etc2Rgb8A1Unorm,
            Self::Etc2Rgb8A1UnormSrgb => wgpu::TextureFormat::Etc2Rgb8A1UnormSrgb,
            Self::Etc2Rgba8Unorm => wgpu::TextureFormat::Etc2Rgba8Unorm,
            Self::Etc2Rgba8UnormSrgb => wgpu::TextureFormat::Etc2Rgba8UnormSrgb,
            Self::EacR11Unorm => wgpu::TextureFormat::EacR11Unorm,
            Self::EacR11Snorm => wgpu::TextureFormat::EacR11Snorm,
            Self::EacRg11Unorm => wgpu::TextureFormat::EacRg11Unorm,
            Self::EacRg11Snorm => wgpu::TextureFormat::EacRg11Snorm,
            Self::Astc { block, srgb } => wgpu::TextureFormat::Astc {
                block: block.to_wgpu(),
                channel: if srgb { wgpu::AstcChannel::UnormSrgb } else { wgpu::AstcChannel::Unorm },
            },
        }
    }

    /// 显卡硬件直传所需的 `wgpu::Features`
    pub const fn required_wgpu_feature(self) -> wgpu::Features {
        match self {
            Self::Bc1RgbaUnorm
            | Self::Bc1RgbaUnormSrgb
            | Self::Bc2RgbaUnorm
            | Self::Bc2RgbaUnormSrgb
            | Self::Bc3RgbaUnorm
            | Self::Bc3RgbaUnormSrgb
            | Self::Bc4RUnorm
            | Self::Bc4RSnorm
            | Self::Bc5RgUnorm
            | Self::Bc5RgSnorm
            | Self::Bc6hRgbUfloat
            | Self::Bc6hRgbFloat
            | Self::Bc7RgbaUnorm
            | Self::Bc7RgbaUnormSrgb => wgpu::Features::TEXTURE_COMPRESSION_BC,
            Self::Etc2Rgb8Unorm
            | Self::Etc2Rgb8UnormSrgb
            | Self::Etc2Rgb8A1Unorm
            | Self::Etc2Rgb8A1UnormSrgb
            | Self::Etc2Rgba8Unorm
            | Self::Etc2Rgba8UnormSrgb
            | Self::EacR11Unorm
            | Self::EacR11Snorm
            | Self::EacRg11Unorm
            | Self::EacRg11Snorm => wgpu::Features::TEXTURE_COMPRESSION_ETC2,
            Self::Astc { .. } => wgpu::Features::TEXTURE_COMPRESSION_ASTC,
        }
    }

    /// 对应的标准 Vulkan `VkFormat` 数值（供测试或 KTX2 封装）
    pub const fn to_vk_format(self) -> u32 {
        match self {
            Self::Bc1RgbaUnorm => 133,
            Self::Bc1RgbaUnormSrgb => 134,
            Self::Bc2RgbaUnorm => 135,
            Self::Bc2RgbaUnormSrgb => 136,
            Self::Bc3RgbaUnorm => 137,
            Self::Bc3RgbaUnormSrgb => 138,
            Self::Bc4RUnorm => 139,
            Self::Bc4RSnorm => 140,
            Self::Bc5RgUnorm => 141,
            Self::Bc5RgSnorm => 142,
            Self::Bc6hRgbUfloat => 143,
            Self::Bc6hRgbFloat => 144,
            Self::Bc7RgbaUnorm => 145,
            Self::Bc7RgbaUnormSrgb => 146,
            Self::Etc2Rgb8Unorm => 147,
            Self::Etc2Rgb8UnormSrgb => 148,
            Self::Etc2Rgb8A1Unorm => 149,
            Self::Etc2Rgb8A1UnormSrgb => 150,
            Self::Etc2Rgba8Unorm => 151,
            Self::Etc2Rgba8UnormSrgb => 152,
            Self::EacR11Unorm => 153,
            Self::EacR11Snorm => 154,
            Self::EacRg11Unorm => 155,
            Self::EacRg11Snorm => 156,
            Self::Astc { block, srgb } => {
                let base = match block {
                    AstcBlockSize::B4x4 => 157,
                    AstcBlockSize::B5x4 => 159,
                    AstcBlockSize::B5x5 => 161,
                    AstcBlockSize::B6x5 => 163,
                    AstcBlockSize::B6x6 => 165,
                    AstcBlockSize::B8x5 => 167,
                    AstcBlockSize::B8x6 => 169,
                    AstcBlockSize::B8x8 => 171,
                    AstcBlockSize::B10x5 => 173,
                    AstcBlockSize::B10x6 => 175,
                    AstcBlockSize::B10x8 => 177,
                    AstcBlockSize::B10x10 => 179,
                    AstcBlockSize::B12x10 => 181,
                    AstcBlockSize::B12x12 => 183,
                };
                if srgb { base + 1 } else { base }
            }
        }
    }

    /// 从标准 `VkFormat` 数值解析压缩格式
    pub const fn from_vk_format(vk: u32) -> Option<Self> {
        match vk {
            131 | 133 => Some(Self::Bc1RgbaUnorm),
            132 | 134 => Some(Self::Bc1RgbaUnormSrgb),
            135 => Some(Self::Bc2RgbaUnorm),
            136 => Some(Self::Bc2RgbaUnormSrgb),
            137 => Some(Self::Bc3RgbaUnorm),
            138 => Some(Self::Bc3RgbaUnormSrgb),
            139 => Some(Self::Bc4RUnorm),
            140 => Some(Self::Bc4RSnorm),
            141 => Some(Self::Bc5RgUnorm),
            142 => Some(Self::Bc5RgSnorm),
            143 => Some(Self::Bc6hRgbUfloat),
            144 => Some(Self::Bc6hRgbFloat),
            145 => Some(Self::Bc7RgbaUnorm),
            146 => Some(Self::Bc7RgbaUnormSrgb),
            147 => Some(Self::Etc2Rgb8Unorm),
            148 => Some(Self::Etc2Rgb8UnormSrgb),
            149 => Some(Self::Etc2Rgb8A1Unorm),
            150 => Some(Self::Etc2Rgb8A1UnormSrgb),
            151 => Some(Self::Etc2Rgba8Unorm),
            152 => Some(Self::Etc2Rgba8UnormSrgb),
            153 => Some(Self::EacR11Unorm),
            154 => Some(Self::EacR11Snorm),
            155 => Some(Self::EacRg11Unorm),
            156 => Some(Self::EacRg11Snorm),
            157 => Some(Self::Astc { block: AstcBlockSize::B4x4, srgb: false }),
            158 => Some(Self::Astc { block: AstcBlockSize::B4x4, srgb: true }),
            159 => Some(Self::Astc { block: AstcBlockSize::B5x4, srgb: false }),
            160 => Some(Self::Astc { block: AstcBlockSize::B5x4, srgb: true }),
            161 => Some(Self::Astc { block: AstcBlockSize::B5x5, srgb: false }),
            162 => Some(Self::Astc { block: AstcBlockSize::B5x5, srgb: true }),
            163 => Some(Self::Astc { block: AstcBlockSize::B6x5, srgb: false }),
            164 => Some(Self::Astc { block: AstcBlockSize::B6x5, srgb: true }),
            165 => Some(Self::Astc { block: AstcBlockSize::B6x6, srgb: false }),
            166 => Some(Self::Astc { block: AstcBlockSize::B6x6, srgb: true }),
            167 => Some(Self::Astc { block: AstcBlockSize::B8x5, srgb: false }),
            168 => Some(Self::Astc { block: AstcBlockSize::B8x5, srgb: true }),
            169 => Some(Self::Astc { block: AstcBlockSize::B8x6, srgb: false }),
            170 => Some(Self::Astc { block: AstcBlockSize::B8x6, srgb: true }),
            171 => Some(Self::Astc { block: AstcBlockSize::B8x8, srgb: false }),
            172 => Some(Self::Astc { block: AstcBlockSize::B8x8, srgb: true }),
            173 => Some(Self::Astc { block: AstcBlockSize::B10x5, srgb: false }),
            174 => Some(Self::Astc { block: AstcBlockSize::B10x5, srgb: true }),
            175 => Some(Self::Astc { block: AstcBlockSize::B10x6, srgb: false }),
            176 => Some(Self::Astc { block: AstcBlockSize::B10x6, srgb: true }),
            177 => Some(Self::Astc { block: AstcBlockSize::B10x8, srgb: false }),
            178 => Some(Self::Astc { block: AstcBlockSize::B10x8, srgb: true }),
            179 => Some(Self::Astc { block: AstcBlockSize::B10x10, srgb: false }),
            180 => Some(Self::Astc { block: AstcBlockSize::B10x10, srgb: true }),
            181 => Some(Self::Astc { block: AstcBlockSize::B12x10, srgb: false }),
            182 => Some(Self::Astc { block: AstcBlockSize::B12x10, srgb: true }),
            183 => Some(Self::Astc { block: AstcBlockSize::B12x12, srgb: false }),
            184 => Some(Self::Astc { block: AstcBlockSize::B12x12, srgb: true }),
            _ => None,
        }
    }

    /// 计算该格式下 `(w, h)` 单级贴图至少需要的压缩字节数
    pub fn level_byte_size(self, width: u32, height: u32) -> Option<usize> {
        let (bw, bh) = self.block_dimensions();
        let bx = (width.max(1) as usize).div_ceil(bw as usize);
        let by = (height.max(1) as usize).div_ceil(bh as usize);
        bx.checked_mul(by)?.checked_mul(self.block_byte_size() as usize)
    }

    /// 是否支持 CPU 解码退路（BC1–BC7 均支持）
    pub const fn has_cpu_decoder(self) -> bool {
        matches!(
            self,
            Self::Bc1RgbaUnorm
                | Self::Bc1RgbaUnormSrgb
                | Self::Bc2RgbaUnorm
                | Self::Bc2RgbaUnormSrgb
                | Self::Bc3RgbaUnorm
                | Self::Bc3RgbaUnormSrgb
                | Self::Bc4RUnorm
                | Self::Bc4RSnorm
                | Self::Bc5RgUnorm
                | Self::Bc5RgSnorm
                | Self::Bc6hRgbUfloat
                | Self::Bc6hRgbFloat
                | Self::Bc7RgbaUnorm
                | Self::Bc7RgbaUnormSrgb
        )
    }

    /// 是否为浮点 HDR 压缩格式（BC6H）
    pub const fn is_bc6h(self) -> bool {
        matches!(self, Self::Bc6hRgbUfloat | Self::Bc6hRgbFloat)
    }
}

/// 解析后的 KTX2 多级压缩纹理载荷
#[derive(Clone, Debug)]
pub(crate) struct CompressedTexturePayload {
    pub(crate) format: CompressedFormat,
    /// 各级多级纹理的压缩块字节切片（索引 0 为最大级）
    pub(crate) mips: Vec<Arc<[u8]>>,
}

impl CompressedTexturePayload {
    /// 全部层级压缩块的总字节数
    pub(crate) fn byte_len(&self) -> u64 {
        self.mips.iter().map(|m| m.len() as u64).sum()
    }
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
        bytes[off + 4],
        bytes[off + 5],
        bytes[off + 6],
        bytes[off + 7],
    ])
}

/// 判断字节流是否带有 KTX2 文件头标识
pub fn is_ktx2(bytes: &[u8]) -> bool {
    bytes.len() >= KTX2_IDENTIFIER.len() && bytes[..KTX2_IDENTIFIER.len()] == KTX2_IDENTIFIER
}

/// 解析 KTX2 容器中的 2D 预压缩纹理（支持多级纹理，拒绝超压缩转码与坏文件）
pub(crate) fn parse_ktx2(bytes: &[u8]) -> Result<(u32, u32, CompressedTexturePayload), String> {
    if bytes.len() < 80 {
        return Err("KTX2 文件过短（不足 80 字节文件头）".to_owned());
    }
    if bytes[..12] != KTX2_IDENTIFIER {
        return Err("无效的 KTX2 文件标识魔数".to_owned());
    }

    let vk_format = read_u32_le(bytes, 12);
    let _type_size = read_u32_le(bytes, 16);
    let width = read_u32_le(bytes, 20);
    let height = read_u32_le(bytes, 24);
    let depth = read_u32_le(bytes, 28);
    let layer_count = read_u32_le(bytes, 32);
    let face_count = read_u32_le(bytes, 36);
    let level_count_raw = read_u32_le(bytes, 40);
    let supercompression = read_u32_le(bytes, 44);
    let dfd_off = read_u32_le(bytes, 48) as usize;
    let dfd_len = read_u32_le(bytes, 52) as usize;
    let kvd_off = read_u32_le(bytes, 56) as usize;
    let kvd_len = read_u32_le(bytes, 60) as usize;
    let sgd_off = read_u64_le(bytes, 64);
    let sgd_len = read_u64_le(bytes, 72);

    if supercompression != 0 {
        return Err(format!(
            "不支持 KTX2 超压缩方案 {supercompression}（不支持超压缩转码，请使用无超压缩的预压缩 KTX2 文件）"
        ));
    }
    if vk_format == 0 {
        return Err("不支持 vkFormat = 0 的通用超压缩 KTX2 纹理（不支持运行时转码，请预先压缩为 BC / ASTC / ETC2）".to_owned());
    }
    let format = CompressedFormat::from_vk_format(vk_format)
        .ok_or_else(|| format!("不支持的 KTX2 像素格式（vkFormat = {vk_format}），目前仅支持预压缩 BC1–7、ASTC、ETC2/EAC"))?;

    if width == 0 || height == 0 {
        return Err(format!("无效的 KTX2 纹理尺寸：{width}×{height}"));
    }
    if width > MAX_KTX2_DIM || height > MAX_KTX2_DIM {
        return Err(format!("KTX2 纹理尺寸 {width}×{height} 超过上限 {MAX_KTX2_DIM}"));
    }
    if depth > 1 {
        return Err(format!("不支持 3D KTX2 纹理（pixelDepth = {depth}）"));
    }
    if layer_count > 1 {
        return Err(format!("不支持纹理数组 KTX2（layerCount = {layer_count}）"));
    }
    if face_count != 1 {
        return Err(format!("不支持立方体贴图 KTX2（faceCount = {face_count}）"));
    }

    let level_count = level_count_raw.max(1);
    let max_possible_levels = width.max(height).ilog2() + 1;
    if level_count > MAX_KTX2_LEVELS || level_count > max_possible_levels {
        return Err(format!(
            "KTX2 多级纹理层数 {level_count} 超出该尺寸合法上限（最多 {max_possible_levels} 级）"
        ));
    }

    // 校验头索引区不越界
    let check_range = |off: usize, len: usize, name: &str| -> Result<(), String> {
        if len == 0 {
            return Ok(());
        }
        let end = off.checked_add(len).ok_or_else(|| format!("KTX2 {name} 偏移溢出"))?;
        if end > bytes.len() {
            return Err(format!("KTX2 {name} 区域越界（{off}..{end} 超出文件大小 {}）", bytes.len()));
        }
        Ok(())
    };
    check_range(dfd_off, dfd_len, "DFD")?;
    check_range(kvd_off, kvd_len, "KVD")?;
    if sgd_len > 0 {
        let sgd_end = sgd_off.checked_add(sgd_len).ok_or_else(|| "KTX2 SGD 偏移溢出".to_owned())?;
        if sgd_end > bytes.len() as u64 {
            return Err("KTX2 SGD 区域越界".to_owned());
        }
    }

    let index_table_bytes = (level_count as usize)
        .checked_mul(24)
        .and_then(|n| n.checked_add(80))
        .ok_or_else(|| "KTX2 级索引表大小溢出".to_owned())?;
    if index_table_bytes > bytes.len() {
        return Err("KTX2 文件在多级纹理索引表处截断".to_owned());
    }

    let mut mips = Vec::with_capacity(level_count as usize);
    for level in 0..level_count {
        let entry_off = 80 + (level as usize) * 24;
        let byte_offset = read_u64_le(bytes, entry_off);
        let byte_length = read_u64_le(bytes, entry_off + 8);
        let uncompressed_len = read_u64_le(bytes, entry_off + 16);

        if uncompressed_len != 0 && uncompressed_len != byte_length {
            return Err(format!(
                "KTX2 第 {level} 级压缩长度（{byte_length}）与未压缩长度（{uncompressed_len}）不一致"
            ));
        }

        let mip_w = (width >> level).max(1);
        let mip_h = (height >> level).max(1);
        let min_bytes = format
            .level_byte_size(mip_w, mip_h)
            .ok_or_else(|| format!("KTX2 第 {level} 级字节数计算溢出"))?;

        let off_usize = usize::try_from(byte_offset).map_err(|_| format!("KTX2 第 {level} 级偏移越界"))?;
        let len_usize = usize::try_from(byte_length).map_err(|_| format!("KTX2 第 {level} 级长度越界"))?;
        let end_usize = off_usize.checked_add(len_usize).ok_or_else(|| format!("KTX2 第 {level} 级区间溢出"))?;
        if end_usize > bytes.len() {
            return Err(format!(
                "KTX2 第 {level} 级数据越界（{off_usize}..{end_usize} 超出文件大小 {}）",
                bytes.len()
            ));
        }
        if len_usize < min_bytes {
            return Err(format!(
                "KTX2 第 {level} 级（{mip_w}×{mip_h}）数据不足：需要至少 {min_bytes} 字节，实际 {len_usize} 字节"
            ));
        }
        mips.push(Arc::from(&bytes[off_usize..off_usize + min_bytes]));
    }

    Ok((width, height, CompressedTexturePayload { format, mips }))
}

/// 将单级 BC1–BC5 / BC7 压缩数据在 CPU 上解码为 RGBA8 字节流
pub(crate) fn decode_bc_level_rgba8(format: CompressedFormat, width: u32, height: u32, data: &[u8]) -> Result<Vec<u8>, String> {
    match format {
        CompressedFormat::Bc1RgbaUnorm | CompressedFormat::Bc1RgbaUnormSrgb => {
            bc::decode_4x4_blocks_rgba8(width, height, 8, data, bc::decode_bc1_block)
        }
        CompressedFormat::Bc2RgbaUnorm | CompressedFormat::Bc2RgbaUnormSrgb => {
            bc::decode_4x4_blocks_rgba8(width, height, 16, data, bc::decode_bc2_block)
        }
        CompressedFormat::Bc3RgbaUnorm | CompressedFormat::Bc3RgbaUnormSrgb => {
            bc::decode_4x4_blocks_rgba8(width, height, 16, data, bc::decode_bc3_block)
        }
        CompressedFormat::Bc4RUnorm => bc::decode_4x4_blocks_rgba8(width, height, 8, data, |b, out| bc::decode_bc4_block(b, false, out)),
        CompressedFormat::Bc4RSnorm => bc::decode_4x4_blocks_rgba8(width, height, 8, data, |b, out| bc::decode_bc4_block(b, true, out)),
        CompressedFormat::Bc5RgUnorm => bc::decode_4x4_blocks_rgba8(width, height, 16, data, |b, out| bc::decode_bc5_block(b, false, out)),
        CompressedFormat::Bc5RgSnorm => bc::decode_4x4_blocks_rgba8(width, height, 16, data, |b, out| bc::decode_bc5_block(b, true, out)),
        CompressedFormat::Bc7RgbaUnorm | CompressedFormat::Bc7RgbaUnormSrgb => bc7::decode_bc7_rgba8(width, height, data),
        CompressedFormat::Bc6hRgbUfloat | CompressedFormat::Bc6hRgbFloat => {
            Err("BC6H 是浮点 HDR 格式，请使用浮点解码接口（decode_bc6h_to_rgba_f32）".to_owned())
        }
        other => Err(format!("压缩格式 {other:?} 没有内置 CPU 解码器，需要 GPU 设备支持对应压缩特性")),
    }
}

/// 将单级 BC6H 压缩数据解码为 RGBA 浮点数组 `[f32; 4]`
pub(crate) fn decode_bc6h_level_rgba_f32(format: CompressedFormat, width: u32, height: u32, data: &[u8]) -> Result<Vec<[f32; 4]>, String> {
    match format {
        CompressedFormat::Bc6hRgbUfloat => bc6h::decode_bc6h_rgba_f32(width, height, false, data),
        CompressedFormat::Bc6hRgbFloat => bc6h::decode_bc6h_rgba_f32(width, height, true, data),
        other => Err(format!("格式 {other:?} 不是 BC6H 浮点压缩格式")),
    }
}

/// 将单级 BC6H 压缩数据解码并打包为 `Rgba16Float` 字节流（每像素 8 字节，供无 BC 硬件特性时上传 GPU）
pub(crate) fn decode_bc6h_level_rgba16f_bytes(format: CompressedFormat, width: u32, height: u32, data: &[u8]) -> Result<Vec<u8>, String> {
    let pixels = decode_bc6h_level_rgba_f32(format, width, height, data)?;
    let mut out = Vec::with_capacity(pixels.len() * 8);
    for px in pixels {
        for c in px {
            out.extend_from_slice(&crate::half::f32_to_f16_bits(c).to_ne_bytes());
        }
    }
    Ok(out)
}

/// 按规范打包最小合法 KTX2 容器（无超压缩，可带多级纹理，便于测试与工具生成）
pub fn pack_ktx2(width: u32, height: u32, format: CompressedFormat, mips: &[&[u8]]) -> Vec<u8> {
    let level_count = mips.len().max(1) as u32;
    let header_and_index = 80 + (level_count as usize) * 24;
    // 对齐到 16 字节起放数据块
    let data_start = header_and_index.div_ceil(16) * 16;

    let mut offsets = Vec::with_capacity(mips.len());
    let mut cursor = data_start;
    for level in mips {
        offsets.push((cursor as u64, level.len() as u64));
        cursor = (cursor + level.len()).div_ceil(16) * 16;
    }

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(&KTX2_IDENTIFIER);
    out.extend_from_slice(&format.to_vk_format().to_le_bytes()); // vkFormat
    out.extend_from_slice(&1u32.to_le_bytes()); // typeSize
    out.extend_from_slice(&width.to_le_bytes()); // pixelWidth
    out.extend_from_slice(&height.to_le_bytes()); // pixelHeight
    out.extend_from_slice(&0u32.to_le_bytes()); // pixelDepth
    out.extend_from_slice(&0u32.to_le_bytes()); // layerCount
    out.extend_from_slice(&1u32.to_le_bytes()); // faceCount
    out.extend_from_slice(&level_count.to_le_bytes()); // levelCount
    out.extend_from_slice(&0u32.to_le_bytes()); // supercompressionScheme = 0 (无超压缩)
    out.extend_from_slice(&0u32.to_le_bytes()); // dfdByteOffset
    out.extend_from_slice(&0u32.to_le_bytes()); // dfdByteLength
    out.extend_from_slice(&0u32.to_le_bytes()); // kvdByteOffset
    out.extend_from_slice(&0u32.to_le_bytes()); // kvdByteLength
    out.extend_from_slice(&0u64.to_le_bytes()); // sgdByteOffset
    out.extend_from_slice(&0u64.to_le_bytes()); // sgdByteLength

    for &(off, len) in &offsets {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    while out.len() < data_start {
        out.push(0);
    }
    for (idx, level) in mips.iter().enumerate() {
        let target_off = offsets[idx].0 as usize;
        while out.len() < target_off {
            out.push(0);
        }
        out.extend_from_slice(level);
    }
    out
}
