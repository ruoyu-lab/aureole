//! 显卡解码、不复制上屏：在渲染用的那块 GPU 上建一个 D3D11 设备交给 Media Foundation 的解码器（DXVA），
//! 解出来的 NV12 / P010 纹理在 GPU 上复制一份到能跨设备共享的纹理（解码器的纹理池马上还回去），
//! 渲染线程用共享句柄在 DX12 设备上打开，按两个平面直接采样。整个过程画面不经过内存。

use std::fmt;
use std::sync::Arc;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIFactory4, IDXGIResource1};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows_core::{Interface, PCWSTR};

use super::error_text;

type Dx12 = wgpu::wgc::api::Dx12;

/// 解码用的 D3D11 设备（和渲染在同一块 GPU 上）和交给解码器的设备管理器
pub(crate) struct D3d {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pub(crate) manager: IMFDXGIDeviceManager,
    /// 等 GPU 把复制做完
    done: ID3D11Query,
    /// 渲染用的设备（`render::Gpu::id`）：换了设备要重建
    pub(crate) gpu_id: u64,
    /// 这块显卡的编号：共享纹理只能在同一块显卡上的设备里打开
    luid: LUID,
}

// SAFETY: D3D11 设备开了多线程保护；解码器和复制只在拿着它的引擎线程上用
unsafe impl Send for D3d {}

impl D3d {
    /// 在 `gpu` 那块显卡上建解码用的设备。不是 DX12 后端、设备没开 NV12 纹理格式时返回原因
    pub(crate) fn for_gpu(gpu: &render::Gpu) -> Result<Self, String> {
        if !gpu.device.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
            return Err("渲染设备没开 NV12 纹理格式".into());
        }
        // SAFETY: 只在 DX12 后端上取出底层设备，读它所在显卡的编号
        let luid = unsafe { gpu.device.as_hal::<Dx12>().ok_or("渲染设备不是 DX12 后端")?.raw_device().GetAdapterLuid() };
        let fail = |what: &'static str| move |e: windows_core::Error| format!("{what}：{}", error_text(&e));
        // SAFETY: 按编号找到那块显卡，在上面建 D3D11 设备；输出指针都指向本地变量
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(fail("建不了 DXGI 工厂"))?;
            let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(luid).map_err(fail("找不到渲染用的显卡"))?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(fail("建不了解码用的 D3D11 设备"))?;
            let (Some(device), Some(context)) = (device, context) else { return Err("D3D11 设备没建出来".into()) };
            // 解码器在自己的线程上也会用这个设备
            let _ = device.cast::<ID3D10Multithread>().map_err(fail("设备不支持多线程保护"))?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(fail("建不了设备管理器"))?;
            let manager = manager.ok_or("设备管理器没建出来")?;
            manager.ResetDevice(&device, token).map_err(fail("设备交不给设备管理器"))?;
            let mut done = None;
            device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut done)).map_err(fail("建不了查询"))?;
            Ok(Self { device, context, manager, done: done.ok_or("查询没建出来")?, gpu_id: gpu.id(), luid })
        }
    }

    /// 解码器给的纹理（纹理数组里的第 `index` 层）左上角 `width × height` 复制到一张能共享的新纹理，等复制做完，返回共享句柄
    pub(crate) fn share(&self, source: &ID3D11Texture2D, index: u32, width: u32, height: u32, ten_bit: bool) -> Result<SharedFrame, String> {
        let fail = |what: &'static str| move |e: windows_core::Error| format!("{what}：{}", error_text(&e));
        // NV12 / P010 的宽高要是偶数
        let (width, height) = (width.next_multiple_of(2), height.next_multiple_of(2));
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: if ten_bit { DXGI_FORMAT_P010 } else { DXGI_FORMAT_NV12 },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            // 不能采样的纹理在 DX12 那边建不了着色器资源视图
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        };
        // SAFETY: 设备、上下文有效；复制的范围不超过两张纹理（源比画面大或一样大）；查询的结果是一个 BOOL
        unsafe {
            let mut texture = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(fail("建不了共享纹理"))?;
            let texture: ID3D11Texture2D = texture.ok_or("共享纹理没建出来")?;
            let area = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
            let (dst, src): (ID3D11Resource, ID3D11Resource) = (texture.cast().map_err(fail("纹理"))?, source.cast().map_err(fail("纹理"))?);
            self.context.CopySubresourceRegion(&dst, 0, 0, 0, 0, &src, index, Some(&area));
            self.context.End(&self.done);
            self.context.Flush();
            // 复制做完了才交出去：DX12 那边读的时候不用再同步
            let mut finished = windows::core::BOOL(0);
            while finished.0 == 0 {
                if self.context.GetData(&self.done, Some((&raw mut finished).cast()), size_of_val(&finished) as u32, 0).is_err() {
                    return Err("等不到复制做完".into());
                }
                if finished.0 == 0 {
                    std::thread::yield_now();
                }
            }
            let handle = texture
                .cast::<IDXGIResource1>()
                .map_err(fail("纹理不能共享"))?
                .CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0, PCWSTR::null())
                .map_err(fail("拿不到共享句柄"))?;
            Ok(SharedFrame(Arc::new(Shared { handle, _texture: texture, width, height, ten_bit, luid: self.luid })))
        }
    }
}

struct Shared {
    handle: HANDLE,
    /// 拉住解码这边的纹理，直到画面用完
    _texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    ten_bit: bool,
    luid: LUID,
}

// SAFETY: 句柄和纹理建好以后不再改，只读（打开句柄、最后关掉）；D3D11 设备开着多线程保护
unsafe impl Send for Shared {}
// SAFETY: 同上
unsafe impl Sync for Shared {}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: 句柄是 CreateSharedHandle 给的，只在这里关一次
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// 显卡上解出来的一帧：能在渲染设备上打开的共享纹理
#[derive(Clone)]
pub(crate) struct SharedFrame(Arc<Shared>);

impl fmt::Debug for SharedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SharedFrame({}×{}{})", self.0.width, self.0.height, if self.0.ten_bit { "，10 位" } else { "" })
    }
}

impl SharedFrame {
    pub(crate) fn ten_bit(&self) -> bool {
        self.0.ten_bit
    }

    /// 在 `device` 上打开成一张 NV12 / P010 纹理（不复制）。不在解码的那块显卡上、不是 DX12 后端、格式没开时返回原因
    pub(crate) fn open(&self, device: &wgpu::Device) -> Result<wgpu::Texture, String> {
        let s = &self.0;
        let format = if s.ten_bit { wgpu::TextureFormat::P010 } else { wgpu::TextureFormat::NV12 };
        if !device.features().contains(format.required_features()) || (s.ten_bit && !device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)) {
            return Err(format!("GPU 设备没开 {format:?} 纹理格式"));
        }
        let size = wgpu::Extent3d { width: s.width, height: s.height, depth_or_array_layers: 1 };
        // SAFETY: 只在 DX12 后端上取出底层设备；共享句柄有效（`Shared` 还拉着）；用它建的纹理交给同一个设备，
        // 格式、大小、层数、级数和 D3D11 那边建的一致
        let hal_texture = unsafe {
            let hal = device.as_hal::<Dx12>().ok_or("GPU 设备不是 DX12 后端")?;
            let luid = hal.raw_device().GetAdapterLuid();
            if (luid.LowPart, luid.HighPart) != (s.luid.LowPart, s.luid.HighPart) {
                return Err("这一帧是在另一块显卡上解的".into());
            }
            let mut resource: Option<ID3D12Resource> = None;
            hal.raw_device().OpenSharedHandle(s.handle, &mut resource).map_err(|e| format!("共享纹理打不开：{}", error_text(&e)))?;
            let resource = resource.ok_or("共享纹理打不开")?;
            <Dx12 as wgpu::hal::Api>::Device::texture_from_raw(resource, format, wgpu::TextureDimension::D2, size, 1, 1)
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("显卡解出的视频帧"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY: 底层纹理建在这个设备上，描述和它一致，只拿来采样
        Ok(unsafe { device.create_texture_from_hal::<Dx12>(hal_texture, &desc, wgpu::TextureUses::RESOURCE) })
    }
}
