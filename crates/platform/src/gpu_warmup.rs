//! 提前建好 GPU 适配器的设备（Windows，D3D12）。
//!
//! wgpu 枚举 DX12 适配器时在每一块上都建一个 D3D12 设备来问能力，一块接一块，每块都要加载、初始化那家的驱动。
//! 一台独立显卡 + 核显的台式机上有四个适配器（同一块独立显卡列了两次，还有 WARP），一共约 300 ms，
//! 占启动到第一帧的三分之二，而且要等窗口建好以后才开始。
//!
//! D3D12 的设备在一个进程里每个适配器只有一个：已经有了再建，拿回的是同一个（约 0.2 ms）。所以 `App::run` 一开始
//! 就在后台线程上把每个适配器的设备建好、拿着，和建事件循环、窗口同时进行；wgpu 枚举时拿回的是同一批设备，
//! 选中的适配器、设备、能力都和原来一样。几个设备同时建并不更快（运行时、驱动里是排着的），所以一个线程依次建。
//!
//! wgpu 枚举完、选好适配器以后用 [`GpuWarmup::release`] 放掉拿着的设备：没选中的适配器的设备跟着 wgpu 放掉的
//! 一起销毁，要在后台线程上调用；调用的线程要在销毁选中的设备之前等它放完（两个线程同时进 D3D12 会死锁，
//! 见渲染器的 `release_in_background`）。D3D12 的调试层要在建第一个设备之前打开，所以要求了校验时调用方不该用它。
//! 别的平台上什么都不做。

/// 提前建好、拿着的 GPU 设备：[`GpuWarmup::release`] 放掉；不调用就丢掉时后台线程自己放掉，不等
#[derive(Debug)]
pub struct GpuWarmup {
    /// 发送端丢掉时后台线程放掉设备、退出
    #[cfg(target_os = "windows")]
    thread: Option<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl GpuWarmup {
    /// 让后台线程放掉拿着的设备，等它放完再返回（没选中的适配器的设备这时销毁，要几十到几百毫秒）：在后台线程上调用
    pub fn release(self) {
        #[cfg(target_os = "windows")]
        if let Some((signal, thread)) = self.thread {
            drop(signal);
            let _ = thread.join();
        }
    }
}

/// 在后台线程上把每个 GPU 适配器的设备建好、拿着，直到放掉返回的句柄（见模块说明）。别的平台上什么都不做
pub fn warm_up_gpu_devices() -> GpuWarmup {
    GpuWarmup {
        #[cfg(target_os = "windows")]
        thread: imp::start(),
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::sync::mpsc;

    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::core::{GUID, HRESULT, IUnknown, Interface};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

    /// `ID3D12Device` 的接口标识（d3d12.h）
    const ID3D12_DEVICE: GUID = GUID::from_u128(0x189819f1_1db6_4b57_be54_1821339b85f7);
    /// `D3D_FEATURE_LEVEL_11_0`：和 wgpu 建设备时要的一样
    const FEATURE_LEVEL_11_0: i32 = 0xb000;

    /// d3d12.dll 里的 `D3D12CreateDevice`
    type CreateDevice = unsafe extern "system" fn(adapter: *mut c_void, level: i32, riid: *const GUID, device: *mut *mut c_void) -> HRESULT;

    /// 开后台线程建设备：返回"放掉"的发送端和线程；线程开不起来时是 `None`（照旧由 wgpu 自己建）
    pub(super) fn start() -> Option<(mpsc::Sender<()>, std::thread::JoinHandle<()>)> {
        let (release, released) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("aureole-gpu-warmup".into())
            .spawn(move || {
                let devices = create_devices();
                // 等调用方放掉句柄（发送端丢掉时 recv 返回）
                let _ = released.recv();
                drop(devices);
            })
            .ok()?;
        Some((release, thread))
    }

    /// 每个 DXGI 适配器建一个 D3D12 设备，返回拿着的设备；d3d12.dll、DXGI 用不了时是空的
    pub(super) fn create_devices() -> Vec<IUnknown> {
        let Some(create) = create_device_fn() else { return Vec::new() };
        // SAFETY: 没有要满足的前提，失败时返回错误
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return Vec::new() };
        let mut devices = Vec::new();
        for index in 0.. {
            // SAFETY: 编号越界时返回错误（DXGI_ERROR_NOT_FOUND），这里就停
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else { break };
            let mut device: *mut c_void = std::ptr::null_mut();
            // SAFETY: 适配器是有效的 COM 对象；接口标识、功能级别是 d3d12.h 里的值；成功时 `device` 是一个
            // 带着一份引用的 ID3D12Device，失败时不写
            let result = unsafe { create(adapter.as_raw(), FEATURE_LEVEL_11_0, &ID3D12_DEVICE, &mut device) };
            if result.is_ok() && !device.is_null() {
                // SAFETY: 成功时 `device` 是有效的 COM 对象，带着一份引用，交给 IUnknown 在丢掉时释放
                devices.push(unsafe { IUnknown::from_raw(device) });
            }
        }
        devices
    }

    /// d3d12.dll 里的 `D3D12CreateDevice`；系统没有时是 `None`。进程里只找一次，模块不释放（wgpu 也加载它）
    fn create_device_fn() -> Option<CreateDevice> {
        static FUNCTION: OnceLock<Option<CreateDevice>> = OnceLock::new();
        *FUNCTION.get_or_init(|| {
            let name: Vec<u16> = "d3d12.dll".encode_utf16().chain(Some(0)).collect();
            // SAFETY: 名字以 0 结尾；只在系统目录里找，不会加载到别处的同名文件。模块一直不释放，下面的函数指针一直有效
            let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if module.is_null() {
                return None;
            }
            // SAFETY: 模块有效，名字是以 0 结尾的 ASCII；找到的地址按 d3d12.h 里的签名转换（见上面的类型），找不到时是 None
            unsafe {
                let create = GetProcAddress(module, c"D3D12CreateDevice".as_ptr().cast())?;
                Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDevice>(create))
            }
        })
    }

}
