//! 单图层、无压缩、按扫描行写出的线性半浮点图像。只需要顺序写入，不要求目标可寻址。

use std::io::{self, Write};

use crate::half::f32_to_f16_bits;
use crate::light::HdrImage;

const CHANNELS: [(u8, usize); 4] = [(b'A', 3), (b'B', 2), (b'G', 1), (b'R', 0)];

fn attribute(header: &mut Vec<u8>, name: &str, kind: &str, data: &[u8]) {
    header.extend_from_slice(name.as_bytes());
    header.push(0);
    header.extend_from_slice(kind.as_bytes());
    header.push(0);
    header.extend_from_slice(&(data.len() as i32).to_le_bytes());
    header.extend_from_slice(data);
}

fn scanline_header(width: u32, height: u32) -> Vec<u8> {
    let mut hdr = Vec::with_capacity(400);
    hdr.extend_from_slice(&20000630u32.to_le_bytes());
    hdr.extend_from_slice(&2u32.to_le_bytes());
    let mut channels = Vec::new();
    for (name, _) in CHANNELS {
        channels.extend_from_slice(&[name, 0]);
        channels.extend_from_slice([1i32, 0, 1, 1].map(i32::to_le_bytes).as_flattened());
    }
    channels.push(0);
    attribute(&mut hdr, "channels", "chlist", &channels);
    attribute(&mut hdr, "compression", "compression", &[0]);
    let bounds = [0, 0, width - 1, height - 1].map(u32::to_le_bytes);
    for name in ["dataWindow", "displayWindow"] {
        attribute(&mut hdr, name, "box2i", bounds.as_flattened());
    }
    attribute(&mut hdr, "lineOrder", "lineOrder", &[0]);
    attribute(&mut hdr, "pixelAspectRatio", "float", &1f32.to_le_bytes());
    attribute(&mut hdr, "screenWindowCenter", "v2f", &[0; 8]);
    attribute(&mut hdr, "screenWindowWidth", "float", &1f32.to_le_bytes());
    let primaries = [0.64, 0.33, 0.30, 0.60, 0.15, 0.06, 0.3127, 0.3290].map(f32::to_le_bytes);
    attribute(&mut hdr, "chromaticities", "chromaticities", primaries.as_flattened());
    hdr.push(0);
    hdr
}

impl HdrImage {
    /// 写出无压缩的 EXR 文件，线性 sRGB 原色与 D65 白点，半浮点 RGBA。
    /// 输入为直通 alpha，按文件约定预乘。超出有限半精度范围的分量饱和，NaN 写成零。
    /// 只暂存一行。可传文件、缓冲写入器或字节向量。
    pub fn write_exr(&self, mut output: impl Write) -> io::Result<()> {
        let (w, h) = (self.width, self.height);
        let components = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
        if w == 0 || h == 0 || w > i32::MAX as u32 / 8 || h > i32::MAX as u32 || components != Some(self.rgba.len()) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "线性图像的尺寸或分量个数不合法"));
        }
        let header = scanline_header(w, h);
        output.write_all(&header)?;
        let row_bytes = w * 8;
        let mut offset = header.len() as u64 + u64::from(h) * 8;
        for _ in 0..h {
            output.write_all(&offset.to_le_bytes())?;
            offset += u64::from(row_bytes) + 8;
        }
        let mut row = Vec::with_capacity(row_bytes as usize + 8);
        for (y, pixels) in self.rgba.chunks_exact(w as usize * 4).enumerate() {
            row.clear();
            row.extend_from_slice(&(y as u32).to_le_bytes());
            row.extend_from_slice(&row_bytes.to_le_bytes());
            for (_, c) in CHANNELS {
                for px in pixels.as_chunks::<4>().0 {
                    let a = px[3].clamp(0.0, 1.0);
                    let value = if c == 3 { a } else { px[c] * a };
                    row.extend_from_slice(&f32_to_f16_bits(value).to_le_bytes());
                }
            }
            output.write_all(&row)?;
        }
        Ok(())
    }
}
