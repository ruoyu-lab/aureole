//! 通知激活器（COM 类）的 CLSID：由包标识符算出来，同一个应用每次一样，换了机器、重装也一样。
//!
//! 算法是名字派生的 UUID 第 5 版（SHA-1）：命名空间是 [`NAMESPACE`]，名字是包标识符的 UTF-8 字节。
//! 框架运行时（`platform` 的 Windows 部分）照同一个算法算出同一个值去登记类工厂，改了要两边一起改。
//! 自己写安装程序时也能照着算，比如 Python 的 `uuid.uuid5(uuid.UUID("4bf37837-ec40-4b4c-a83f-df5682c24a18"), "com.example.notes")`。

/// Aureole 的命名空间：`4bf37837-ec40-4b4c-a83f-df5682c24a18`
const NAMESPACE: [u8; 16] = [0x4b, 0xf3, 0x78, 0x37, 0xec, 0x40, 0x4b, 0x4c, 0xa8, 0x3f, 0xdf, 0x56, 0x82, 0xc2, 0x4a, 0x18];

/// 包标识符 → 通知激活器的 CLSID，写成带花括号的大写形式（`{7A4D93AF-BAC2-5CA3-BE41-589D39720209}`），
/// 注册表（`Software\Classes\CLSID\{…}`）和快捷方式的 `System.AppUserModel.ToastActivatorCLSID` 都认这个写法
pub fn notification_activator_clsid(identifier: &str) -> String {
    let mut name = NAMESPACE.to_vec();
    name.extend_from_slice(identifier.as_bytes());
    let digest = sha1(&name);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // 版本号 5、变体 10xx（RFC 9562）
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().map(|byte| format!("{byte:02X}")).collect::<String>();
    format!("{{{}-{}-{}-{}-{}}}", hex(0..4), hex(4..6), hex(6..8), hex(8..10), hex(10..16))
}

/// SHA-1（FIPS 180-4），只用来派生名字 UUID，不当安全用途
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5a82_7999),
                20..40 => (b ^ c ^ d, 0x6ed9_eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (value, add) in state.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut out = [0u8; 20];
    for (bytes, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = value.to_be_bytes();
    }
    out
}
