//! 给打好的 .deb 加上装好以后要跑的脚本（`postinst`）：cargo-packager 不支持安装脚本，打出来的包里文件的权限也是
//! 固定的（可执行的 755、别的 644），设不了 setuid 位。用到 CEF 视图的应用要在装好以后把 `chrome-sandbox` 设成
//! 属于 root、带 setuid 位（子进程的沙箱，见 `webview`）。
//!
//! .deb 是一个 ar 归档：`debian-binary`、`control.tar.gz`（包的说明和脚本）、`data.tar.gz`（装的文件）。这里只换
//! `control.tar.gz`：解开、加上脚本、再压回去，别的成员原样留着。

use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

/// ar 归档的开头
const MAGIC: &[u8] = b"!<arch>\n";
/// 包的说明和脚本所在的成员
const CONTROL: &str = "control.tar.gz";

/// ar 归档里的一个成员
struct Member {
    name: String,
    /// 成员头里名字、大小以外的部分（修改时间、属主、属组、权限），原样写回去
    header: [u8; 32],
    data: Vec<u8>,
}

/// 给 `deb` 加上维护脚本（`postinst` 装好以后、`postrm` 卸载以后，以 root 跑的 sh 脚本）。已经有的换掉
pub fn add_scripts(deb: &Path, scripts: &[(&str, &str)]) -> Result<(), String> {
    let bytes = std::fs::read(deb).map_err(|e| format!("读不了 {}：{e}", deb.display()))?;
    let mut members = read_ar(&bytes).ok_or_else(|| format!("{} 不是 .deb（ar 归档）", deb.display()))?;
    let control = members.iter_mut().find(|m| m.name == CONTROL).ok_or_else(|| format!("{} 里没有 {CONTROL}", deb.display()))?;
    for (name, script) in scripts {
        control.data = with_script(&control.data, name, script)?;
    }
    std::fs::write(deb, write_ar(&members)).map_err(|e| format!("写不了 {}：{e}", deb.display()))
}

/// 读 ar 归档的成员；格式不对时 `None`
fn read_ar(bytes: &[u8]) -> Option<Vec<Member>> {
    let mut rest = bytes.strip_prefix(MAGIC)?;
    let mut members = Vec::new();
    while !rest.is_empty() {
        let header = rest.get(..60)?;
        let name = std::str::from_utf8(&header[..16]).ok()?.trim_end().trim_end_matches('/').to_owned();
        let size: usize = std::str::from_utf8(&header[48..58]).ok()?.trim().parse().ok()?;
        let data = rest.get(60..60 + size)?.to_vec();
        members.push(Member { name, header: header[16..48].try_into().ok()?, data });
        // 成员按偶数字节对齐
        rest = rest.get(60 + size + size % 2..).unwrap_or_default();
    }
    Some(members)
}

/// 写 ar 归档（大小按内容重新写）
fn write_ar(members: &[Member]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for member in members {
        out.extend_from_slice(format!("{:<16}", member.name).as_bytes());
        // 修改时间、属主、属组、权限原样；大小重写
        out.extend_from_slice(&member.header);
        out.extend_from_slice(format!("{:<10}", member.data.len()).as_bytes());
        out.extend_from_slice(b"`\n");
        out.extend_from_slice(&member.data);
        if member.data.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    out
}

/// 压缩过的控制信息（tar.gz）里加上脚本 `name`（可执行），同名的换掉
fn with_script(control: &[u8], name: &str, script: &str) -> Result<Vec<u8>, String> {
    let mut tar = Vec::new();
    GzDecoder::new(control).read_to_end(&mut tar).map_err(|e| format!("解不开 {CONTROL}：{e}"))?;
    let mut entries = read_tar(&tar).ok_or_else(|| format!("{CONTROL} 里的 tar 格式不对"))?;
    entries.retain(|entry| entry.name.trim_start_matches("./") != name);
    entries.push(TarEntry { name: format!("./{name}"), mode: 0o755, data: script.as_bytes().to_vec(), directory: false });
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&write_tar(&entries)).map_err(|e| format!("压不了 {CONTROL}：{e}"))?;
    encoder.finish().map_err(|e| format!("压不了 {CONTROL}：{e}"))
}

/// tar 里的一项（控制信息里只有普通文件和目录）
struct TarEntry {
    name: String,
    mode: u32,
    data: Vec<u8>,
    directory: bool,
}

/// 读 tar（ustar、GNU 格式；只认普通文件和目录，名字不超过 100 字节——控制信息里都是这样）
fn read_tar(bytes: &[u8]) -> Option<Vec<TarEntry>> {
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 512 <= bytes.len() {
        let header = &bytes[at..at + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let text = |range: std::ops::Range<usize>| std::str::from_utf8(&header[range]).ok().map(|s| s.trim_end_matches('\0').trim().to_owned());
        let name = text(0..100)?;
        let mode = u32::from_str_radix(&text(100..108)?, 8).ok()?;
        let size = usize::from_str_radix(&text(124..136)?, 8).ok()?;
        let directory = header[156] == b'5';
        let data = bytes.get(at + 512..at + 512 + size)?.to_vec();
        entries.push(TarEntry { name, mode, data, directory });
        at += 512 + size.div_ceil(512) * 512;
    }
    Some(entries)
}

/// 写 tar（ustar；属主是 root，修改时间是 0，和 cargo-packager 一样不带机器上的信息）
fn write_tar(entries: &[TarEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        let mut header = [0u8; 512];
        let put = |header: &mut [u8; 512], at: usize, text: &str| header[at..at + text.len()].copy_from_slice(text.as_bytes());
        put(&mut header, 0, &entry.name);
        put(&mut header, 100, &format!("{:07o}\0", entry.mode));
        put(&mut header, 108, "0000000\0");
        put(&mut header, 116, "0000000\0");
        put(&mut header, 124, &format!("{:011o}\0", if entry.directory { 0 } else { entry.data.len() }));
        put(&mut header, 136, "00000000000\0");
        header[156] = if entry.directory { b'5' } else { b'0' };
        put(&mut header, 257, "ustar\0");
        put(&mut header, 263, "00");
        put(&mut header, 265, "root");
        put(&mut header, 297, "root");
        // 校验和：先当成 8 个空格算
        header[148..156].copy_from_slice(b"        ");
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        put(&mut header, 148, &format!("{sum:06o}\0 "));
        out.extend_from_slice(&header);
        if !entry.directory {
            out.extend_from_slice(&entry.data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
    }
    // 结尾两个空块
    out.resize(out.len() + 1024, 0);
    out
}
