//! Media Foundation 解画面：H.264、HEVC（装了扩展、显卡支持时还有 AV1、VP9）。
//!
//! 系统的 H.264 / HEVC 解码器要"起始码"写法（每个 NAL 前面是 `00 00 00 01`），参数集也要在码流里：
//! 文件里是长度前缀的写法、参数集在解码器配置里，所以喂之前换一下，关键帧前面补上参数集。
//! 渲染用的 GPU 设备已经有了（窗口开着）、是 DX12 后端时，在同一块显卡上建 D3D11 设备交给解码器，显卡解码、
//! 共享纹理上屏（`d3d`）；还没有设备时先用内存路径（解成内存里的 NV12 / P010，走上传），等有了设备、到下一个关键帧换过去。

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFSample, IMFTransform, MF_MT_FRAME_SIZE, MF_SA_D3D11_AWARE, MFT_MESSAGE_SET_D3D_MANAGER, MF_MT_INTERLACE_MODE, MF_MT_SUBTYPE, MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFVideoFormat_AV1,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_VP90, MFVideoInterlace_Progressive,
};
use windows_core::{GUID, Interface};

use super::d3d::D3d;
use super::error_text;
use super::mf::{Output, Transform, from_hns, media_type, read_sample};
use crate::decode::VideoDecoder;
use crate::error::MediaError;
use crate::frame::{PixelFormat, Plane, VideoFrame};
use crate::info::{Codec, ColorInfo, VideoTrackInfo};
use crate::packet::Packet;

/// 输出的排法
#[derive(Clone, Copy, Debug)]
struct Layout {
    ten_bit: bool,
    /// 解码器给的帧大小（常常按 16 对齐，比画面大一点）
    width: u32,
    height: u32,
}

pub(crate) struct MfVideo {
    transform: Transform,
    codec: Codec,
    /// NAL 长度前缀几个字节（H.264 / HEVC）
    nal: usize,
    /// 关键帧前面补的参数集（起始码写法）
    params: Vec<u8>,
    layout: Layout,
    /// 画面实际的大小（不含对齐多出来的）
    size: (u32, u32),
    color: ColorInfo,
    track: VideoTrackInfo,
    /// 显卡解码用的设备（没有时解到内存里）
    d3d: Option<D3d>,
    /// 上次为哪个渲染设备试过显卡解码（`None`：还没有渲染设备）
    tried_gpu: Option<u64>,
}

// SAFETY: 解码器只在拿着它的那条线程（引擎线程）上用；系统的变换器在多线程套间里
unsafe impl Send for MfVideo {}

pub(crate) fn decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>, MediaError> {
    let (transform, layout) = build(track, None)?;
    let params = match track.codec {
        Codec::H264 => avc_params(&track.config),
        Codec::Hevc => hevc_params(&track.config),
        _ => Vec::new(),
    };
    Ok(Box::new(MfVideo {
        transform,
        codec: track.codec,
        nal: usize::from(track.nal_length_size.clamp(1, 4)),
        params,
        layout,
        size: (track.width, track.height),
        color: track.color,
        track: track.clone(),
        d3d: None,
        tried_gpu: None,
    }))
}

/// 找解码器、设好输入输出格式、开始。给了 `d3d` 时叫解码器在那个设备上用显卡解（解码器不支持时返回错误）
fn build(track: &VideoTrackInfo, d3d: Option<&D3d>) -> Result<(Transform, Layout), MediaError> {
    let subtype = match track.codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
        Codec::Vp9 => MFVideoFormat_VP90,
        other => return Err(MediaError::unsupported(other, "系统的解码不支持这种编码")),
    };
    let mft = Transform::find(MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video, subtype, track.codec)?;
    if let Some(d3d) = d3d {
        // SAFETY: 读解码器的属性；把设备管理器交给它（消息参数是接口指针，解码器自己加引用）
        unsafe {
            let aware = mft.GetAttributes().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE)).unwrap_or(0);
            if aware == 0 {
                return Err(MediaError::decode("系统的解码器不会用显卡解"));
            }
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, d3d.manager.as_raw() as usize)
                .map_err(|e| MediaError::decode(format!("解码器用不了这块显卡：{}", error_text(&e))))?;
        }
    }
    let input = media_type(MFMediaType_Video, subtype)?;
    // SAFETY: 设输入类型的属性，交给解码器
    unsafe {
        let _ = input.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(track.width) << 32 | u64::from(track.height));
        let _ = input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
        mft.SetInputType(0, &input, 0).map_err(|e| MediaError::unsupported(track.codec, format!("系统的解码器不收这种输入：{}", error_text(&e))))?;
    }
    let layout = choose_output(&mft, track.bit_depth() > 8)?;
    Ok((Transform::start(mft)?, layout))
}

/// 在解码器给的输出格式里挑 NV12（10 位挑 P010），设上；返回帧的排法
fn choose_output(mft: &IMFTransform, ten_bit: bool) -> Result<Layout, MediaError> {
    let wanted: [GUID; 2] = if ten_bit { [MFVideoFormat_P010, MFVideoFormat_NV12] } else { [MFVideoFormat_NV12, MFVideoFormat_P010] };
    for want in wanted {
        for i in 0.. {
            // SAFETY: 变换器有效；列举到头时返回错误
            let Ok(t) = (unsafe { mft.GetOutputAvailableType(0, i) }) else { break };
            // SAFETY: 读类型的属性
            let (subtype, size) = unsafe { (t.GetGUID(&MF_MT_SUBTYPE), t.GetUINT64(&MF_MT_FRAME_SIZE)) };
            if subtype.ok() != Some(want) {
                continue;
            }
            // SAFETY: 设输出类型
            unsafe { mft.SetOutputType(0, &t, 0) }.map_err(|e| MediaError::decode(format!("设不了输出格式：{}", error_text(&e))))?;
            let size = size.unwrap_or(0);
            return Ok(Layout { ten_bit: want == MFVideoFormat_P010, width: (size >> 32) as u32, height: size as u32 });
        }
    }
    Err(MediaError::decode("系统的解码器给不出 NV12 / P010"))
}

impl MfVideo {
    /// 把能取的输出都取出来
    fn pull(&mut self, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        loop {
            let ten_bit = self.layout.ten_bit;
            let mut new_layout = None;
            let output = self.transform.output(&mut |mft| {
                new_layout = Some(choose_output(mft, ten_bit)?);
                Ok(())
            })?;
            if let Some(l) = new_layout {
                self.layout = l;
            }
            match output {
                Output::Sample(sample) => {
                    // SAFETY: 读样本的时间、时长
                    let (time, duration) = unsafe { (from_hns(sample.GetSampleTime().unwrap_or(0)), from_hns(sample.GetSampleDuration().unwrap_or(0))) };
                    let frame = match self.on_gpu(&sample, time)? {
                        Some(frame) => frame,
                        None => read_sample(&sample, |data, pitch| self.frame(time, data, pitch))??,
                    };
                    out(frame.with_duration(duration));
                }
                Output::NeedInput => return Ok(()),
                Output::Changed => {}
            }
        }
    }

    /// 显卡解码时：样本里的 D3D11 纹理复制成共享纹理，做成引擎的帧。样本在内存里时返回 `None`
    fn on_gpu(&self, sample: &IMFSample, time: crate::time::MediaTime) -> Result<Option<VideoFrame>, MediaError> {
        let Some(d3d) = &self.d3d else { return Ok(None) };
        // SAFETY: 读样本的第一个缓冲；是显卡上的缓冲时取出纹理和它在纹理数组里的层
        let texture = unsafe {
            let Ok(buffer) = sample.GetBufferByIndex(0) else { return Ok(None) };
            let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() else { return Ok(None) };
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).map_err(|e| MediaError::decode(format!("拿不到解出来的纹理：{}", error_text(&e))))?;
            // 接过 GetResource 加的那个引用
            let texture = ID3D11Texture2D::from_raw(raw);
            (texture, dxgi.GetSubresourceIndex().unwrap_or(0))
        };
        let (width, height) = (self.size.0.min(self.layout.width.max(1)), self.size.1.min(self.layout.height.max(1)));
        let shared = d3d.share(&texture.0, texture.1, width, height, self.layout.ten_bit).map_err(MediaError::decode)?;
        Ok(Some(VideoFrame::native(time, shared, width, height, self.color.resolved(height))))
    }

    /// 渲染设备有了（或者换了）：到关键帧时试着换成显卡解码。先把旧解码器压着的帧倒出来，再换
    fn try_gpu(&mut self, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        let gpu = runtime::gpu_surface::current_gpu();
        let id = gpu.as_ref().map(|g| g.id());
        if id == self.tried_gpu || self.d3d.as_ref().is_some_and(|d| Some(d.gpu_id) == id) {
            return Ok(());
        }
        self.tried_gpu = id;
        let Some(gpu) = gpu else { return Ok(()) };
        let built = D3d::for_gpu(&gpu).map_err(MediaError::decode).and_then(|d3d| build(&self.track, Some(&d3d)).map(|t| (d3d, t)));
        match built {
            Ok((d3d, (transform, layout))) => {
                self.transform.drain();
                self.pull(out)?;
                tracing::debug!("视频改用显卡解码（{}）", gpu.info.name);
                (self.transform, self.layout, self.d3d) = (transform, layout, Some(d3d));
            }
            Err(e) => tracing::debug!("视频用不了显卡解码，解到内存里：{e}"),
        }
        Ok(())
    }

    /// 内存里的 NV12 / P010 换成引擎的帧（复制两个平面）
    fn frame(&self, time: crate::time::MediaTime, data: &[u8], pitch: Option<usize>) -> Result<VideoFrame, MediaError> {
        let bytes = if self.layout.ten_bit { 2 } else { 1 };
        let stride = pitch.unwrap_or(self.layout.width as usize * bytes).max(1);
        // 解码器的帧高（对齐过的）：按数据长度算（Y 一份、CbCr 半份），算不出用输出格式里的
        let rows = (data.len() * 2 / (stride * 3)).max(self.layout.height as usize);
        let luma = stride * rows;
        if data.len() < luma + stride * rows.div_ceil(2) - stride {
            return Err(MediaError::decode(format!("解出来的帧不完整：{} 字节，行距 {stride}、{rows} 行", data.len())));
        }
        let (width, height) = (self.size.0.min(self.layout.width.max(1)), self.size.1.min(rows as u32));
        let planes = vec![
            Plane { data: data[..luma].into(), stride: stride as u32 },
            Plane { data: data[luma..(luma + stride * rows.div_ceil(2)).min(data.len())].into(), stride: stride as u32 },
        ];
        let format = if self.layout.ten_bit { PixelFormat::P010 } else { PixelFormat::Nv12 };
        VideoFrame::from_planes(time, format, width, height, planes, self.color.resolved(height))
    }

    /// 长度前缀的包换成起始码写法；关键帧前面补参数集
    fn annex_b(&self, packet: &Packet) -> Vec<u8> {
        if !matches!(self.codec, Codec::H264 | Codec::Hevc) {
            return packet.data.to_vec();
        }
        let mut out = Vec::with_capacity(packet.data.len() + self.params.len() + 16);
        if packet.keyframe {
            out.extend_from_slice(&self.params);
        }
        let (data, n) = (&packet.data[..], self.nal);
        let mut at = 0;
        while at + n <= data.len() {
            let len = data[at..at + n].iter().fold(0usize, |acc, &b| acc << 8 | usize::from(b));
            at += n;
            let Some(nal) = data.get(at..at + len) else { break };
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            at += len;
        }
        out
    }
}

impl VideoDecoder for MfVideo {
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: "Media Foundation", hardware_accelerated: self.d3d.as_ref().map(|_| true) }
    }

    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        if self.codec == Codec::Vp9
            && let Some(profile) = vp9_profile(&packet.data)
            && profile & 1 == 1
        {
            // 系统的解码器（显卡）只解 4:2:0：别的不报错也不出画面，先说清楚
            return Err(MediaError::unsupported(Codec::Vp9, format!("VP9 档次 {profile}（4:4:4、4:2:2 或者 RGB）系统解不了，只支持档次 0、2（4:2:0）")));
        }
        if packet.keyframe {
            self.try_gpu(out)?;
        }
        let data = self.annex_b(packet);
        if data.is_empty() {
            return Ok(());
        }
        // 解码器满了：先取输出再喂
        if !self.transform.input(&data, packet.pts, packet.duration)? {
            self.pull(out)?;
            if !self.transform.input(&data, packet.pts, packet.duration)? {
                return Err(MediaError::decode("系统的解码器一直不收新的包"));
            }
        }
        self.pull(out)
    }

    fn drain(&mut self, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        self.transform.drain();
        self.pull(out)
    }

    fn reset(&mut self) {
        self.transform.flush();
    }
}

/// VP9 帧头里的档次（0 到 3）：开头两位是帧标记 `10`，接着是档次的低位、高位
fn vp9_profile(frame: &[u8]) -> Option<u8> {
    let b = *frame.first()?;
    (b >> 6 == 0b10).then_some(((b >> 4) & 1) << 1 | ((b >> 5) & 1))
}

/// avcC 里的 SPS、PPS，换成起始码写法
fn avc_params(c: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 5;
    let sets = |count: usize, at: &mut usize, out: &mut Vec<u8>| {
        for _ in 0..count {
            let Some(len) = c.get(*at..*at + 2).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))) else { return };
            let Some(nal) = c.get(*at + 2..*at + 2 + len) else { return };
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            *at += 2 + len;
        }
    };
    let Some(&n) = c.get(at) else { return out };
    at += 1;
    sets(usize::from(n & 0x1f), &mut at, &mut out);
    let Some(&n) = c.get(at) else { return out };
    at += 1;
    sets(usize::from(n), &mut at, &mut out);
    out
}

/// hvcC 里的 VPS、SPS、PPS（从第 22 个字节开始的几组），换成起始码写法
fn hevc_params(c: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let Some(&groups) = c.get(22) else { return out };
    let mut at = 23;
    for _ in 0..groups {
        let Some(count) = c.get(at + 1..at + 3).map(|b| u16::from_be_bytes([b[0], b[1]])) else { break };
        at += 3;
        for _ in 0..count {
            let Some(len) = c.get(at..at + 2).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))) else { return out };
            let Some(nal) = c.get(at + 2..at + 2 + len) else { return out };
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            at += 2 + len;
        }
    }
    out
}
