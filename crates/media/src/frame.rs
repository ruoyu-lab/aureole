//! 解码出来的东西：一帧画面（内存里的平面、GPU 上的纹理，或者系统解码器给的硬件缓冲）和一段声音（交错的浮点样本）

use std::sync::Arc;

use crate::error::MediaError;
use crate::info::ColorInfo;
use crate::time::MediaTime;

/// 内存里画面的像素排法
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PixelFormat {
    /// 8 位 YUV 4:2:0，三个平面（Y、U、V）
    Yuv420p,
    /// 8 位 YUV 4:2:0，两个平面（Y，UV 交错）
    Nv12,
    /// 10 位 YUV 4:2:0，两个平面，每个值占 16 位、有效位在高处
    P010,
    /// 8 位 RGBA，一个平面
    Rgba8,
    /// 8 位 BGRA，一个平面
    Bgra8,
}

impl PixelFormat {
    /// 有几个平面
    pub fn plane_count(self) -> usize {
        match self {
            Self::Yuv420p => 3,
            Self::Nv12 | Self::P010 => 2,
            Self::Rgba8 | Self::Bgra8 => 1,
        }
    }

    /// 第 `plane` 个平面的宽高（像素）和每个像素几个字节
    pub(crate) fn plane_geometry(self, plane: usize, width: u32, height: u32) -> ([u32; 2], u32) {
        let half = [width.div_ceil(2), height.div_ceil(2)];
        match (self, plane) {
            (Self::Yuv420p, 0) | (Self::Nv12, 0) => ([width, height], 1),
            (Self::Yuv420p, _) => (half, 1),
            (Self::Nv12, _) => (half, 2),
            (Self::P010, 0) => ([width, height], 2),
            (Self::P010, _) => (half, 4),
            (Self::Rgba8 | Self::Bgra8, _) => ([width, height], 4),
        }
    }

    /// 是不是 YUV（要按矩阵换成 RGB）
    pub fn is_yuv(self) -> bool {
        matches!(self, Self::Yuv420p | Self::Nv12 | Self::P010)
    }
}

/// 内存里的一个平面：数据和每行的字节数
#[derive(Clone, Debug, PartialEq)]
pub struct Plane {
    /// 数据（共享的：几处拿着都不复制）
    pub data: Arc<[u8]>,
    /// 每行多少字节（可以比有效像素宽，多出来的是对齐的空白）
    pub stride: u32,
}

/// 内存里的一帧画面
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CpuPicture {
    pub(crate) format: PixelFormat,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) planes: Vec<Plane>,
}

/// 一帧画面放在哪
#[derive(Clone, Debug)]
pub(crate) enum Picture {
    /// 内存里：上屏时传到 GPU 上
    Cpu(CpuPicture),
    /// 已经在框架共用的 GPU 设备上的 RGBA 纹理：直接采样
    Texture(wgpu::Texture),
    /// 系统解码器给的硬件缓冲（macOS 上是 IOSurface 底的像素缓冲）：直接包成纹理，不复制
    #[cfg(target_vendor = "apple")]
    Native(crate::platform::apple::PixelBuffer),
    /// 显卡解出来的帧（Windows 上能跨设备共享的 D3D11 纹理）：在渲染设备上打开，不复制
    #[cfg(windows)]
    Native(crate::platform::windows::d3d::SharedFrame),
}

/// 解码出来的一帧画面
#[derive(Clone, Debug)]
pub struct VideoFrame {
    time: MediaTime,
    duration: MediaTime,
    width: u32,
    height: u32,
    color: ColorInfo,
    pub(crate) picture: Picture,
}

impl VideoFrame {
    pub(crate) fn supplement_hdr(&mut self, hdr: crate::HdrMetadata) {
        if self.color.is_hdr() { self.color.hdr.supplement(hdr); }
    }

    /// 内存里的一帧：`planes` 按 `format` 的平面顺序给，每个平面的数据要够 `stride × 行数`
    pub fn from_planes(time: MediaTime, format: PixelFormat, width: u32, height: u32, planes: Vec<Plane>, color: ColorInfo) -> Result<Self, MediaError> {
        if width == 0 || height == 0 {
            return Err(MediaError::invalid("画面的宽高是零"));
        }
        if planes.len() != format.plane_count() {
            return Err(MediaError::invalid(format!("{format:?} 要 {} 个平面，给了 {} 个", format.plane_count(), planes.len())));
        }
        for (i, plane) in planes.iter().enumerate() {
            let ([w, h], bytes) = format.plane_geometry(i, width, height);
            let row = u64::from(w) * u64::from(bytes);
            let need = u64::from(plane.stride) * u64::from(h.saturating_sub(1)) + row;
            if u64::from(plane.stride) < row || (plane.data.len() as u64) < need {
                return Err(MediaError::invalid(format!("第 {i} 个平面不够大：每行 {} 字节、共 {} 字节，要 {row} / {need}", plane.stride, plane.data.len())));
            }
        }
        Ok(Self { time, duration: MediaTime::ZERO, width, height, color, picture: Picture::Cpu(CpuPicture { format, width, height, planes }) })
    }

    /// 已经在框架共用的 GPU 设备上的纹理（`aureole::gpu::offscreen_gpu` 拿到的设备）：
    /// 格式是 `Rgba8Unorm`、`Rgba8UnormSrgb`、`Bgra8Unorm`、`Bgra8UnormSrgb` 或 `Rgba16Float`，能采样。
    /// PQ 和 HLG 编码的纹理须使用非 sRGB 格式。线性 HDR 使用 `Rgba16Float`，以
    /// [`ColorInfo::REFERENCE_WHITE_NITS`] 为 1.0，用 [`crate::HdrMetadata::max_cll`] 声明峰值。
    pub fn from_texture(time: MediaTime, texture: wgpu::Texture, color: ColorInfo) -> Result<Self, MediaError> {
        use wgpu::TextureFormat as F;
        if !matches!(texture.format(), F::Rgba8Unorm | F::Rgba8UnormSrgb | F::Bgra8Unorm | F::Bgra8UnormSrgb | F::Rgba16Float) {
            return Err(MediaError::invalid(format!("画面纹理的格式 {:?} 不支持", texture.format())));
        }
        if texture.format().is_srgb() && color.is_hdr() {
            return Err(MediaError::invalid("PQ 和 HLG 编码的纹理必须使用非 sRGB 采样格式"));
        }
        if !texture.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) {
            return Err(MediaError::invalid("画面纹理不能采样（缺 TEXTURE_BINDING）"));
        }
        let (width, height) = (texture.width(), texture.height());
        Ok(Self { time, duration: MediaTime::ZERO, width, height, color, picture: Picture::Texture(texture) })
    }

    #[cfg(target_vendor = "apple")]
    pub(crate) fn native(time: MediaTime, buffer: crate::platform::apple::PixelBuffer, color: ColorInfo) -> Self {
        let [width, height] = buffer.size();
        Self { time, duration: MediaTime::ZERO, width, height, color, picture: Picture::Native(buffer) }
    }

    /// 显卡解出来的帧；`width × height` 是画面的大小（共享纹理的宽高按偶数取，可能大一个像素）
    #[cfg(windows)]
    pub(crate) fn native(time: MediaTime, frame: crate::platform::windows::d3d::SharedFrame, width: u32, height: u32, color: ColorInfo) -> Self {
        Self { time, duration: MediaTime::ZERO, width, height, color, picture: Picture::Native(frame) }
    }

    /// 带上时长
    pub fn with_duration(mut self, duration: MediaTime) -> Self {
        self.duration = duration;
        self
    }

    /// 显示时间
    pub fn time(&self) -> MediaTime {
        self.time
    }

    /// 时长；不知道时是零
    pub fn duration(&self) -> MediaTime {
        self.duration
    }

    /// 宽高（像素）
    pub fn size(&self) -> [u32; 2] {
        [self.width, self.height]
    }

    /// 颜色怎么解释
    pub fn color(&self) -> ColorInfo {
        self.color
    }
}

/// 解码出来的一段声音：交错排列的 32 位浮点样本（`[左, 右, 左, 右, …]`），范围大致在 -1 到 1
#[derive(Clone, Debug, PartialEq)]
pub struct AudioBuffer {
    time: MediaTime,
    sample_rate: u32,
    channels: u16,
    samples: Vec<f32>,
}

impl AudioBuffer {
    /// 一段声音：`samples` 的个数要是 `channels` 的整数倍
    pub fn new(time: MediaTime, sample_rate: u32, channels: u16, samples: Vec<f32>) -> Result<Self, MediaError> {
        if sample_rate == 0 || channels == 0 {
            return Err(MediaError::invalid("声音的采样率或声道数是零"));
        }
        if !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(MediaError::invalid(format!("{} 个样本不是 {channels} 个声道的整数倍", samples.len())));
        }
        Ok(Self { time, sample_rate, channels, samples })
    }

    /// 开始的时间
    pub fn time(&self) -> MediaTime {
        self.time
    }

    /// 采样率
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 声道数
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// 交错的样本
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// 每个声道多少个样本
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels)
    }

    /// 时长
    pub fn duration(&self) -> MediaTime {
        MediaTime::from_rational(self.frames() as i64, self.sample_rate)
    }

    /// 裁掉指定时刻起的样本，避免设备预读把区间以后的声音也放出来。
    pub(crate) fn trim_end_at(&mut self, end: MediaTime) {
        if self.time + self.duration() > end {
            let frames = (end - self.time).to_rational(self.sample_rate).max(0) as usize;
            self.samples.truncate(frames.min(self.frames()) * usize::from(self.channels));
        }
    }

    /// 去掉开头 `frames` 个（每声道）样本：精确跳转时扔掉目标时间之前的部分
    pub(crate) fn trim_front(&mut self, frames: usize) {
        let n = (frames * usize::from(self.channels)).min(self.samples.len());
        self.samples.drain(..n);
        self.time += MediaTime::from_rational(frames as i64, self.sample_rate);
    }
}
