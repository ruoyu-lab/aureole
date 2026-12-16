//! DVD 四色子画面。控制序列决定显示时间、两场的扫描线偏移、调色板映射与透明度。
use super::*;
use aureole_core::Color;

#[derive(Debug, PartialEq)]
pub(super) struct Image {
    pub(super) data: Arc<[u8]>,
    offsets: [usize; 2],
    palette: [[u8; 4]; 4],
}

struct Nibbles<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Nibbles<'_> {
    fn run(&mut self, remaining: usize) -> Option<(usize, usize)> {
        let mut code = 0usize;
        for threshold in [1, 4, 16, 64] {
            if code >= threshold {
                break;
            }
            let b = self.bytes.get(self.at / 2)?;
            let nibble = if self.at.is_multiple_of(2) { b >> 4 } else { b & 15 };
            self.at += 1;
            code = code * 16 + nibble as usize;
        }
        let count = if code < 4 { remaining } else { code / 4 };
        (count <= remaining).then_some((count, code & 3))
    }
}

impl Image {
    pub(super) fn decode(&self, size: [u32; 2]) -> Option<Arc<[u8]>> {
        let mut out = vec![0; area(size)? * 4];
        let width = size[0] as usize;
        for (parity, offset) in self.offsets.into_iter().enumerate() {
            let mut field = Nibbles { bytes: &self.data, at: offset * 2 };
            for line in out.chunks_exact_mut(width * 4).skip(parity).step_by(2) {
                let mut x = 0;
                while x < width {
                    let (n, color) = field.run(width - x)?;
                    line[x * 4..(x + n) * 4].as_chunks_mut::<4>().0.fill(self.palette[color]);
                    x += n;
                }
                field.at = field.at.next_multiple_of(2);
            }
        }
        Some(out.into())
    }
}

pub(crate) struct Dvd {
    size: [u32; 2],
    palette: [Color; 16],
}

fn coords(data: &mut &[u8]) -> Option<(u32, u32)> {
    let v = take(data, 3)?;
    let a = u32::from(v[0]) * 16 + u32::from(v[1] >> 4);
    let b = u32::from(v[1] & 15) * 256 + u32::from(v[2]);
    Some((a, b.checked_sub(a)? + 1))
}

impl Dvd {
    pub(crate) fn new(header: &str) -> Self {
        let mut size = [720, 576];
        let mut palette = std::array::from_fn(|i| {
            let v = (i * 17) as u8;
            Color::rgb(v, v, v)
        });
        for line in header.lines().map(str::trim) {
            if let Some((w, h)) = line.strip_prefix("size:").and_then(|s| s.trim().split_once('x'))
                && let (Ok(w), Ok(h)) = (w.parse(), h.parse())
                && area([w, h]).is_some()
            {
                size = [w, h];
            }
            if let Some(colors) = line.strip_prefix("palette:") {
                for (entry, s) in palette.iter_mut().zip(colors.split(',')) {
                    if let Some(c) = Color::parse_hex(s) {
                        *entry = c;
                    }
                }
            }
        }
        Self { size, palette }
    }

    pub(crate) fn packet(&self, bytes: &[u8], pts: MediaTime, duration: MediaTime) -> Option<SubtitleCue> {
        let mut data = bytes;
        let len = usize::from(word(&mut data)?);
        let first = usize::from(word(&mut data)?);
        let bytes = bytes.get(..len)?;
        if first < 4 {
            return None;
        }
        let (mut at, mut start, mut stop) = (first, MediaTime::ZERO, None);
        let (mut map, mut opacity) = (0x3210_u16, 0xfff0_u16);
        let (mut bounds, mut offsets) = (None, None);
        loop {
            let mut commands = bytes.get(at..)?;
            let time = MediaTime::from_rational(i64::from(word(&mut commands)?) * 1024, 90_000);
            let next = usize::from(word(&mut commands)?);
            loop {
                match byte(&mut commands)? {
                    0 | 1 => start = time,
                    2 => stop = Some(time),
                    3 => map = word(&mut commands)?,
                    4 => opacity = word(&mut commands)?,
                    5 => {
                        let (x, w) = coords(&mut commands)?;
                        let (y, h) = coords(&mut commands)?;
                        area([w, h])?;
                        bounds = Some(([x, y], [w, h]));
                    }
                    6 => offsets = Some([word(&mut commands)? as usize, word(&mut commands)? as usize]),
                    7 => {
                        let n = usize::from(word(&mut commands)?).checked_sub(2)?;
                        take(&mut commands, n)?;
                    }
                    255 => break,
                    _ => return None,
                }
            }
            if next == at {
                break;
            }
            if next < at + 4 {
                return None;
            }
            at = next;
        }
        let (origin, size) = bounds?;
        let offsets = offsets?;
        if offsets[0] < 4 || offsets[0] >= first || (size[1] > 1 && (offsets[1] < 4 || offsets[1] >= first)) {
            return None;
        }
        let palette = std::array::from_fn(|i| {
            let mut rgba = self.palette[usize::from(map >> (4 * i) & 15)].0;
            rgba[3] = (opacity >> (4 * i) & 15) as u8 * 17;
            rgba
        });
        let img = Image { data: bytes.get(..first)?.into(), offsets, palette };
        let bitmap = SubtitleBitmap { origin, size, canvas: self.size, pixels: SubtitlePixels(Arc::new(Pixels::Dvd(img))) };
        let end = stop.filter(|t| *t > start).unwrap_or(duration);
        Some(cue(pts + start, end - start, vec![bitmap]))
    }
}

/// 从 MPEG-PS 的 private_stream_1 拼接同一个子流的 SPU，允许跨扇区。
fn extract(bytes: &[u8], stream: u8) -> Option<Vec<u8>> {
    let mut data = bytes;
    let mut packet = Vec::new();
    while !data.is_empty() {
        let i = data.windows(4).position(|s| s == [0, 0, 1, 0xbd])?;
        data = &data[i + 4..];
        let len = usize::from(word(&mut data)?);
        let pes = take(&mut data, len)?;
        let payload = pes.get(3 + usize::from(*pes.get(2)?)..)?;
        if payload.first().copied() != Some(0x20 + stream) {
            continue;
        }
        packet.extend_from_slice(&payload[1..]);
        if packet.len() >= 2 {
            let size = usize::from(u16::from_be_bytes([packet[0], packet[1]]));
            if packet.len() >= size {
                packet.truncate(size);
                return Some(packet);
            }
        }
    }
    None
}

/// 解析一对 VobSub 文件。输入依次是 idx 的文字和 sub 的二进制内容，每种语言返回一轨。
pub fn parse_vobsub(idx: &str, sub: &[u8]) -> Result<Vec<SubtitleDocument>, MediaError> {
    let decoder = Dvd::new(idx);
    let mut tracks = Vec::<(Option<String>, Vec<SubtitleCue>)>::new();
    let mut stream = 0;
    let mut entries = Vec::new();
    for line in idx.lines().map(str::trim) {
        if let Some((lang, id)) = line.strip_prefix("id:").and_then(|s| s.split_once(", index:")) {
            stream = id.trim().parse::<u8>().ok().filter(|id| *id < 32).ok_or_else(|| MediaError::invalid("DVD 字幕子流编号不正确"))?;
            tracks.push((Some(lang.trim().into()), Vec::new()));
        }
        if let Some((stamp, pos)) = line.strip_prefix("timestamp:").and_then(|s| s.split_once(", filepos:"))
            && let Some((clock, frac)) = stamp.trim().rsplit_once(':')
            && let Some(pts) = time(&format!("{clock}.{frac}"))
            && let Ok(at) = usize::from_str_radix(pos.trim(), 16)
        {
            if tracks.is_empty() {
                tracks.push((None, Vec::new()));
            }
            entries.push((at, tracks.len() - 1, stream, pts));
        }
    }
    entries.sort_by_key(|e| e.0);
    for (i, &(at, track, id, pts)) in entries.iter().enumerate() {
        let limit = entries.get(i + 1).map_or(sub.len(), |e| e.0);
        if let Some(data) = sub.get(at..limit).and_then(|bytes| extract(bytes, id))
            && let Some(cue) = decoder.packet(&data, pts, MediaTime::ZERO)
        {
            tracks[track].1.push(cue);
        }
    }
    let docs: Vec<_> = tracks
        .into_iter()
        .filter(|(_, cues)| !cues.is_empty())
        .map(|(language, cues)| {
            let mut doc = SubtitleDocument::new(SubtitleFormat::Dvd, cues);
            doc.track.language = language;
            doc
        })
        .collect();
    if docs.is_empty() {
        return Err(MediaError::invalid("没有读到有效的 DVD 字幕"));
    }
    Ok(docs)
}
