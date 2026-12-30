//! 保留旧件的原子替换和文件身份核对。
use std::fs::{self, OpenOptions};
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
pub(super) fn replace(path: &Path, incoming: &Path, _: &Path) -> io::Result<PathBuf> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, incoming, CWD, path, RenameFlags::EXCHANGE)?;
    Ok(incoming.to_owned())
}

#[cfg(windows)]
pub(super) fn replace(path: &Path, incoming: &Path, backup: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (path, incoming, copy) = (wide(path), wide(incoming), wide(backup));
    // SAFETY: 三个 UTF-16 路径均以零结尾且在调用结束前存活。两个保留参数必须为空。
    if unsafe {
        ReplaceFileW(
            path.as_ptr(),
            incoming.as_ptr(),
            copy.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(Error::last_os_error());
    }
    Ok(backup.to_owned())
}

#[cfg(not(any(
    windows,
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android"
)))]
pub(super) fn replace(_: &Path, _: &Path, _: &Path) -> io::Result<PathBuf> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "当前平台不支持保留旧件的原子替换",
    ))
}

pub(super) fn open_regular(path: &Path, writable: bool) -> io::Result<fs::File> {
    open_with_links(path, writable, 1)
}

// 首次发布时草稿和目标短暂指向同一份文件。只在这一步允许这两个链接。
pub(super) fn linked_pair(file: &fs::File, draft: &Path, path: &Path) -> io::Result<bool> {
    let expected = identity(file)?;
    Ok(expected.2 == 2
        && identity(&open_with_links(draft, false, 2)?)? == expected
        && identity(&open_with_links(path, false, 2)?)? == expected)
}

fn open_with_links(path: &Path, writable: bool, links: u64) -> io::Result<fs::File> {
    let invalid = || Error::new(ErrorKind::InvalidInput, "请选择未链接的普通文件");
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(writable);
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() || identity(&file)?.2 != links {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(unix)]
fn identity(file: &fs::File) -> io::Result<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino(), meta.nlink()))
}

#[cfg(windows)]
pub(super) fn identity(file: &fs::File) -> io::Result<(u64, u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 文件句柄由 file 保持打开，info 提供有效且可写的输出空间。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(super::changed());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        info.nNumberOfLinks.into(),
    ))
}

#[cfg(not(any(unix, windows)))]
fn identity(_: &fs::File) -> io::Result<(u64, u64, u64)> {
    Err(Error::new(ErrorKind::Unsupported, "当前平台不支持本地笔记"))
}

pub(super) fn same_file(file: &fs::File, path: &Path) -> io::Result<bool> {
    Ok(identity(file)? == identity(&open_regular(path, false)?)?)
}
