//! GPU 那边系统看到的：整块 GPU 此刻多忙（所有进程合起来），本进程在 GPU 上一共分配了多少显存、系统给的上限。
//! 开发工具的性能页用；渲染器自己记的显存（图集、图片……）在渲染器里。
//!
//! - macOS：忙不忙读 IOKit 里 GPU 的"利用率"，显存问 Metal 设备（Apple 芯片上显存和内存是同一块）
//! - Windows：忙不忙读性能计数器的 3D 引擎，显存问 DXGI 的适配器（按名字找渲染用的那块）
//! - Linux：只有 AMD 的显卡（amdgpu）报忙不忙；显存读不到
//!
//! 只用不需要权限的接口；读不到的是 `None`。

/// 本进程在 GPU 上一共分配的显存（含交换链、驱动自己的）和系统给的上限，字节
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuMemoryUsage {
    /// 分配了的
    pub used: u64,
    /// 上限（macOS 是建议的工作集上限，Windows 是这块显卡给本进程的预算）
    pub budget: Option<u64>,
}

/// 整块 GPU 此刻多忙（所有进程合起来），0 到 100
pub fn busy() -> Option<f32> {
    imp::busy()
}

/// 本进程在叫 `adapter` 的那块 GPU 上分配的显存（名字对不上时用第一块硬件 GPU）
pub fn memory(adapter: &str) -> Option<GpuMemoryUsage> {
    imp::memory(adapter)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::OnceLock;

    use objc2::runtime::AnyObject;
    use objc2::msg_send;

    use super::GpuMemoryUsage;

    type CfRef = *const c_void;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(main_port: u32, matching: *mut c_void, existing: *mut u32) -> i32;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IORegistryEntryCreateCFProperty(entry: u32, key: CfRef, allocator: CfRef, options: u32) -> CfRef;
        fn IOObjectRelease(object: u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(allocator: CfRef, text: *const c_char, encoding: u32) -> CfRef;
        fn CFDictionaryGetValue(dictionary: CfRef, key: CfRef) -> CfRef;
        fn CFNumberGetValue(number: CfRef, kind: isize, out: *mut c_void) -> u8;
        fn CFGetTypeID(object: CfRef) -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFRelease(object: CfRef);
    }

    #[link(name = "Metal", kind = "framework")]
    unsafe extern "C" {
        fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
    }

    const UTF8: u32 = 0x0800_0100;
    const SINT64: isize = 4;

    fn cf_string(text: &CStr) -> CfRef {
        // SAFETY: 以 0 结尾的 UTF-8；返回的字符串由调用方 CFRelease
        unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) }
    }

    pub fn busy() -> Option<f32> {
        let stats_key = cf_string(c"PerformanceStatistics");
        let busy_key = cf_string(c"Device Utilization %");
        let mut iterator = 0u32;
        // SAFETY: 主端口传 0（默认）；IOServiceMatching 返回的字典由 IOServiceGetMatchingServices 收走
        let found = unsafe { IOServiceGetMatchingServices(0, IOServiceMatching(c"IOAccelerator".as_ptr()), &mut iterator) } == 0;
        let mut best: Option<f32> = None;
        loop {
            // SAFETY: 迭代器有效（没找到时不进来）；返回 0 是没有了
            let entry = if found { unsafe { IOIteratorNext(iterator) } } else { 0 };
            if entry == 0 {
                break;
            }
            // SAFETY: entry 有效；返回的属性由这里 CFRelease
            let stats = unsafe { IORegistryEntryCreateCFProperty(entry, stats_key, std::ptr::null(), 0) };
            // SAFETY: 先认类型再取值；字典里取出的值不归这里释放
            unsafe {
                if !stats.is_null() {
                    if CFGetTypeID(stats) == CFDictionaryGetTypeID() {
                        let value = CFDictionaryGetValue(stats, busy_key);
                        let mut percent = 0i64;
                        if !value.is_null() && CFGetTypeID(value) == CFNumberGetTypeID() && CFNumberGetValue(value, SINT64, (&raw mut percent).cast()) != 0 {
                            best = Some(best.unwrap_or(0.0).max(percent as f32));
                        }
                    }
                    CFRelease(stats);
                }
                IOObjectRelease(entry);
            }
        }
        // SAFETY: 都是上面建的，只释放这一次
        unsafe {
            if found {
                IOObjectRelease(iterator);
            }
            CFRelease(stats_key);
            CFRelease(busy_key);
        }
        best.map(|p| p.clamp(0.0, 100.0))
    }

    /// 系统默认的 Metal 设备（Apple 芯片上只有这一块）：整个进程留着一个，不释放
    fn device() -> Option<&'static AnyObject> {
        static DEVICE: OnceLock<usize> = OnceLock::new();
        // SAFETY: 返回已经持有的设备对象或空指针；留着不释放，所以一直有效
        let raw = *DEVICE.get_or_init(|| unsafe { MTLCreateSystemDefaultDevice() } as usize);
        // SAFETY: 不是空指针时是一直有效的设备对象；Metal 设备能从任何线程用
        (raw != 0).then(|| unsafe { &*(raw as *const AnyObject) })
    }

    pub fn memory(_adapter: &str) -> Option<GpuMemoryUsage> {
        let device = device()?;
        // SAFETY: MTLDevice 的这两个属性没有参数，返回整数
        let (used, budget): (usize, u64) = unsafe { (msg_send![device, currentAllocatedSize], msg_send![device, recommendedMaxWorkingSetSize]) };
        Some(GpuMemoryUsage { used: used as u64, budget: (budget > 0).then_some(budget) })
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::Mutex;

    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1};
    use windows::core::Interface;
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };

    use super::GpuMemoryUsage;

    /// 性能计数器的查询：开一次一直用（算百分比要前后两次采样）
    struct Query {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    // SAFETY: 两个句柄只是 PDH 里的编号，只在下面的锁里用
    unsafe impl Send for Query {}

    static QUERY: Mutex<Option<Option<Query>>> = Mutex::new(None);

    fn open() -> Option<Query> {
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        // SAFETY: 实时数据（数据源传空），只写传进去的句柄
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        // 每个进程每个引擎一项：只要 3D 引擎的，加起来是整块 GPU 画图有多忙
        let path: Vec<u16> = "\\GPU Engine(*engtype_3D)\\Utilization Percentage\0".encode_utf16().collect();
        let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
        // SAFETY: 查询句柄有效，路径以 0 结尾
        if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) } != 0 {
            return None;
        }
        // SAFETY: 第一次采样，算百分比要等下一次
        unsafe { PdhCollectQueryData(query) };
        Some(Query { query, counter })
    }

    pub fn busy() -> Option<f32> {
        let mut slot = QUERY.lock().ok()?;
        let query = slot.get_or_insert_with(open).as_ref()?;
        // SAFETY: 查询句柄有效
        if unsafe { PdhCollectQueryData(query.query) } != 0 {
            return None;
        }
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: 先问要多大的缓冲区
        let status = unsafe { PdhGetFormattedCounterArrayW(query.counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut()) };
        if status != PDH_MORE_DATA || size == 0 {
            return (status == 0).then_some(0.0);
        }
        // 按项的对齐分配：项后面跟着各项的名字
        let items = (size as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
        let mut buffer = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); items];
        // SAFETY: 缓冲区至少有 size 字节
        if unsafe { PdhGetFormattedCounterArrayW(query.counter, PDH_FMT_DOUBLE, &mut size, &mut count, buffer.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: 格式是 PDH_FMT_DOUBLE，读联合体里的 double
        let total: f64 = buffer.iter().take(count as usize).map(|item| unsafe { item.FmtValue.Anonymous.doubleValue }).sum();
        Some(total.clamp(0.0, 100.0) as f32)
    }

    pub fn memory(adapter: &str) -> Option<GpuMemoryUsage> {
        // SAFETY: 普通的 COM 调用，失败时返回错误
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut fallback = None;
            let mut chosen = None;
            for i in 0.. {
                let Ok(candidate) = factory.EnumAdapters1(i) else { break };
                let Ok(desc) = candidate.GetDesc1() else { continue };
                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                if String::from_utf16_lossy(&desc.Description[..len]) == adapter {
                    chosen = Some(candidate);
                    break;
                }
                if fallback.is_none() && desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                    fallback = Some(candidate);
                }
            }
            let adapter: IDXGIAdapter3 = chosen.or(fallback)?.cast().ok()?;
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
            Some(GpuMemoryUsage { used: info.CurrentUsage, budget: (info.Budget > 0).then_some(info.Budget) })
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::GpuMemoryUsage;

    pub fn busy() -> Option<f32> {
        // AMD 的驱动在显卡的设备目录里写着此刻多忙；别的驱动没有这个文件
        let cards = std::fs::read_dir("/sys/class/drm").ok()?;
        cards
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.starts_with("card") && !name.contains('-')))
            .filter_map(|entry| std::fs::read_to_string(entry.path().join("device/gpu_busy_percent")).ok()?.trim().parse::<f32>().ok())
            .reduce(f32::max)
    }

    pub fn memory(_adapter: &str) -> Option<GpuMemoryUsage> {
        None
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod imp {
    use super::GpuMemoryUsage;

    pub fn busy() -> Option<f32> {
        None
    }

    pub fn memory(_adapter: &str) -> Option<GpuMemoryUsage> {
        None
    }
}
