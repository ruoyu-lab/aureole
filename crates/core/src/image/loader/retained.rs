//! 已卸载图片的留存。按来源查找，按最后释放时间淘汰，不扫描其他图片。
use std::collections::{BTreeMap, HashMap};
use super::{ImageSource, SourceKey, SourceKind, Status};

struct Saved {
    // 内存图用地址作为键，必须保持来源存活，直到移除索引。
    source: ImageSource,
    status: Status,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Retained {
    by_source: HashMap<SourceKey, u64>,
    by_age: BTreeMap<u64, Saved>,
    sequence: u64,
    bytes: usize,
}

impl Retained {
    pub(super) fn len(&self) -> usize { self.by_source.len() }
    pub(super) fn bytes(&self) -> usize { self.bytes }

    pub(super) fn take(&mut self, key: &SourceKey) -> Option<Status> {
        let age = self.by_source.remove(key)?;
        let saved = self.by_age.remove(&age).expect("图片留存索引不一致");
        self.bytes -= saved.bytes;
        Some(saved.status)
    }

    pub(super) fn save(&mut self, source: &ImageSource, status: Status, budget: usize) {
        // max_size 只缩放解码结果，压缩数据和原始像素仍由缓存持有。
        let original = match &source.kind {
            SourceKind::Bytes(data) | SourceKind::Rgba { pixels: data, .. } => data.len(),
            SourceKind::RgbaF32 { pixels, .. } => std::mem::size_of_val(&**pixels),
            SourceKind::File(_) | SourceKind::Static(_) => 0,
        };
        let bytes = original.saturating_add(status.bytes());
        if bytes == 0 || bytes > budget { return; }
        let key = source.key();
        self.take(&key);
        self.trim(budget - bytes);
        self.sequence += 1;
        self.by_source.insert(key, self.sequence);
        self.by_age.insert(self.sequence, Saved { source: source.clone(), status, bytes });
        self.bytes += bytes;
    }

    pub(super) fn trim(&mut self, budget: usize) {
        while self.bytes > budget {
            let (_, old) = self.by_age.pop_first().expect("留存字节数与图片不一致");
            self.by_source.remove(&old.source.key());
            self.bytes -= old.bytes;
        }
    }
}
