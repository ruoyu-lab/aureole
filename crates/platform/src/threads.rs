//! 本进程的每个线程用了多少 CPU 时间、叫什么（开发工具的性能页按它分开画主线程、渲染线程、后台线程），
//! 和这个线程到现在用了多少 CPU 时间（模拟慢的 CPU 时按它算一段活用了多久）。
//!
//! 只用不需要权限的系统接口：macOS 的 `task_threads`、`thread_info`，Linux 的 `/proc/self/task`，
//! Windows 的线程快照（ToolHelp）和 `GetThreadTimes`。

use std::time::Duration;

/// 一个线程
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadUsage {
    /// 线程的编号：和 [`current_thread_id`] 是同一套
    pub id: u64,
    /// 名字（`std::thread::Builder::name` 起的）；没起名字是空的。Linux 上系统只留前 15 个字节，读回来的是截过的
    pub name: String,
    /// 到现在用掉的 CPU 时间（用户态 + 内核态）
    pub cpu: Duration,
}

/// 本进程此刻的全部线程；读不到时是空的
pub fn threads() -> Vec<ThreadUsage> {
    imp::threads()
}

/// 调用它的线程的编号（和 [`threads`] 里的对得上）
pub fn current_thread_id() -> u64 {
    imp::current_thread_id()
}

/// 调用它的线程到现在用了多少 CPU 时间。Windows 上线程的时间按时钟中断（约 15.6 毫秒）一跳一跳地记，
/// 量一帧不准，返回 `None`
pub fn thread_cpu_time() -> Option<Duration> {
    imp::thread_cpu_time()
}

#[cfg(unix)]
fn clock_thread() -> Option<Duration> {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: CLOCK_THREAD_CPUTIME_ID 是合法的时钟；只写传进去的结构体
    (unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) } == 0).then(|| Duration::new(now.tv_sec as u64, now.tv_nsec as u32))
}

// libc 建议这几个 mach 接口改用另一个 crate，接口本身在系统里没有废弃
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod imp {
    use std::time::Duration;

    use super::ThreadUsage;

    unsafe extern "C" {
        /// libc 里没有：交还 `task_threads` 给的线程端口
        fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
    }

    pub fn threads() -> Vec<ThreadUsage> {
        // SAFETY: mach_task_self 没有参数、不会失败
        let task = unsafe { libc::mach_task_self() };
        let mut list: libc::thread_act_array_t = std::ptr::null_mut();
        let mut count: libc::mach_msg_type_number_t = 0;
        // SAFETY: 只写传进去的两个指针：系统分配的端口数组和个数
        if unsafe { libc::task_threads(task, &mut list, &mut count) } != libc::KERN_SUCCESS || list.is_null() {
            return Vec::new();
        }
        // SAFETY: 成功时 list 指向 count 个线程端口
        let ports = unsafe { std::slice::from_raw_parts(list, count as usize) };
        let out = ports.iter().filter_map(|&port| usage(port)).collect();
        for &port in ports {
            // SAFETY: 每个端口是 task_threads 给的、只交还这一次
            unsafe { mach_port_deallocate(task, port) };
        }
        // SAFETY: 数组是 task_threads 在本任务里分配的，大小正是 count 个端口
        unsafe { libc::vm_deallocate(task, list as libc::vm_address_t, count as usize * size_of::<libc::thread_act_t>()) };
        out
    }

    fn usage(port: libc::thread_act_t) -> Option<ThreadUsage> {
        // SAFETY: 只由整数组成，全零是有效的值
        let mut ident: libc::thread_identifier_info = unsafe { std::mem::zeroed() };
        // SAFETY: 只由整数和字符数组组成，全零是有效的值
        let mut extended: libc::thread_extended_info = unsafe { std::mem::zeroed() };
        let mut n = libc::THREAD_IDENTIFIER_INFO_COUNT;
        // SAFETY: n 是这个结构体的大小（按 integer_t 计），thread_info 最多写这么多
        if unsafe { libc::thread_info(port, libc::THREAD_IDENTIFIER_INFO as u32, (&raw mut ident).cast(), &mut n) } != libc::KERN_SUCCESS {
            return None;
        }
        let mut n = libc::THREAD_EXTENDED_INFO_COUNT;
        // SAFETY: 同上
        if unsafe { libc::thread_info(port, libc::THREAD_EXTENDED_INFO as u32, (&raw mut extended).cast(), &mut n) } != libc::KERN_SUCCESS {
            return None;
        }
        let bytes: Vec<u8> = extended.pth_name.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        let name = String::from_utf8_lossy(&bytes).into_owned();
        // 两个时间都是纳秒
        Some(ThreadUsage { id: ident.thread_id, name, cpu: Duration::from_nanos(extended.pth_user_time + extended.pth_system_time) })
    }

    pub fn current_thread_id() -> u64 {
        let mut id = 0u64;
        // SAFETY: 线程传 0 是调用它的线程；只写传进去的整数
        unsafe { libc::pthread_threadid_np(0, &mut id) };
        id
    }

    pub fn thread_cpu_time() -> Option<Duration> {
        super::clock_thread()
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::time::Duration;

    use super::ThreadUsage;

    pub fn threads() -> Vec<ThreadUsage> {
        let Ok(dir) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
        // SAFETY: _SC_CLK_TCK 是合法的参数名；sysconf 不碰内存，出错时返回 -1（下面只接受正数）
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks <= 0 {
            return Vec::new();
        }
        dir.flatten()
            .filter_map(|entry| {
                let id: u64 = entry.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
                // 第 2 项是括号里的名字（名字里可能有括号、空格：按最后一个右括号分）；之后第 14、15 项是用户态、内核态的时钟周期
                let (open, close) = (stat.find('(')?, stat.rfind(')')?);
                let name = stat[open + 1..close].to_owned();
                let mut rest = stat[close + 2..].split_whitespace().skip(11);
                let user: u64 = rest.next()?.parse().ok()?;
                let system: u64 = rest.next()?.parse().ok()?;
                Some(ThreadUsage { id, name, cpu: Duration::from_secs_f64((user + system) as f64 / ticks as f64) })
            })
            .collect()
    }

    pub fn current_thread_id() -> u64 {
        // SAFETY: gettid 没有参数、不会失败
        unsafe { libc::syscall(libc::SYS_gettid) as u64 }
    }

    pub fn thread_cpu_time() -> Option<Duration> {
        super::clock_thread()
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};

    use super::ThreadUsage;

    pub fn threads() -> Vec<ThreadUsage> {
        // SAFETY: 拍一张全部线程的快照；失败时返回 INVALID_HANDLE_VALUE
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        // SAFETY: 没有参数、不会失败
        let pid = unsafe { GetCurrentProcessId() };
        // SAFETY: 只由整数组成，全零是有效的值；dwSize 按要求先填好
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut out = Vec::new();
        // SAFETY: 快照句柄有效，只写传进去的结构体
        let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid
                && let Some(thread) = usage(entry.th32ThreadID)
            {
                out.push(thread);
            }
            // SAFETY: 同上
            more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        // SAFETY: 快照句柄是上面拿到的，只关这一次
        unsafe { CloseHandle(snapshot) };
        out
    }

    fn usage(id: u32) -> Option<ThreadUsage> {
        // SAFETY: 只要查询的权限；线程已经结束时返回空句柄
        let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
        if handle.is_null() {
            return None;
        }
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: 句柄有效，只写传进去的四个结构体
        let ok = unsafe { GetThreadTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } != 0;
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: 句柄有效；成功时系统分配一段以 0 结尾的宽字符串，用完 LocalFree
        let name = if unsafe { GetThreadDescription(handle, &mut text) } >= 0 && !text.is_null() {
            let mut len = 0;
            // SAFETY: 字符串以 0 结尾
            while unsafe { *text.add(len) } != 0 {
                len += 1;
            }
            // SAFETY: 前 len 个宽字符都在字符串里
            let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
            // SAFETY: 是 GetThreadDescription 分配的，只释放这一次
            unsafe { LocalFree(text.cast()) };
            name
        } else {
            String::new()
        };
        // SAFETY: 句柄是上面打开的，只关这一次
        unsafe { CloseHandle(handle) };
        ok.then(|| ThreadUsage { id: u64::from(id), name, cpu: Duration::from_nanos((ticks(kernel) + ticks(user)) * 100) })
    }

    pub fn current_thread_id() -> u64 {
        // SAFETY: 没有参数、不会失败
        u64::from(unsafe { GetCurrentThreadId() })
    }

    pub fn thread_cpu_time() -> Option<Duration> {
        None
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod imp {
    use std::time::Duration;

    use super::ThreadUsage;

    pub fn threads() -> Vec<ThreadUsage> {
        Vec::new()
    }

    pub fn current_thread_id() -> u64 {
        0
    }

    pub fn thread_cpu_time() -> Option<Duration> {
        #[cfg(unix)]
        return super::clock_thread();
        #[cfg(not(unix))]
        None
    }
}
