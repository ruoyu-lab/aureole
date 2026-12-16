//! 零依赖最小 PNG 编码器（RGBA8，使用 zlib 存储块、标准 CRC32 与 Adler32）。
//! 供 glTF 内嵌贴图与 MTL 外部贴图导出使用。

/// 将紧密排列的 RGBA8 像素编码为标准 PNG 字节流
pub(crate) fn encode_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("PNG 宽高必须大于 0".to_owned());
    }
    let row_bytes = (width as usize).checked_mul(4).ok_or_else(|| "PNG 行字节数溢出".to_owned())?;
    let expected = row_bytes.checked_mul(height as usize).ok_or_else(|| "PNG 像素字节数溢出".to_owned())?;
    if rgba.len() < expected {
        return Err(format!("PNG 像素数据不足：期望 {expected} 字节，实际 {} 字节", rgba.len()));
    }

    // 1. 拼出带行过滤字节（0 = None）的原始扫描行流
    let raw_len = (row_bytes + 1).checked_mul(height as usize).ok_or_else(|| "PNG 原始数据长度溢出".to_owned())?;
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        raw.push(0u8);
        let start = y * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    // 2. 用 zlib 存储块（RFC 1950 + RFC 1951 BTYPE=00）包裹，无第三方依赖
    let block_count = raw.len().div_ceil(u16::MAX as usize).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    zlib.push(0x78); // CMF: Deflate, 32K 窗口
    zlib.push(0x01); // FLG: 无字典，校验位满足 (0x78 * 256 + 0x01) % 31 == 0
    if raw.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    } else {
        let mut offset = 0usize;
        while offset < raw.len() {
            let chunk_len = (raw.len() - offset).min(u16::MAX as usize);
            let is_last = offset + chunk_len == raw.len();
            zlib.push(u8::from(is_last));
            let len16 = chunk_len as u16;
            zlib.extend_from_slice(&len16.to_le_bytes());
            zlib.extend_from_slice(&(!len16).to_le_bytes());
            zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
            offset += chunk_len;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    // 3. 拼装 PNG 文件头与 IHDR / IDAT / IEND 三个数据块
    let mut out = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // 8 位色深
    ihdr[9] = 6; // Truecolor + Alpha (RGBA)
    ihdr[10] = 0; // Deflate 压缩法
    ihdr[11] = 0; // 自适应滤波法
    ihdr[12] = 0; // 无隔行扫描
    write_chunk(&mut out, *b"IHDR", &ihdr);
    write_chunk(&mut out, *b"IDAT", &zlib);
    write_chunk(&mut out, *b"IEND", &[]);
    Ok(out)
}

fn write_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&kind, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}
