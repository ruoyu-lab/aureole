//! 水平分块共享只读场景和纹理，每块只写自己的输出行，坐标仍以完整视口为准。
use super::{Frame, Pixel, Region, Result};
use std::thread;

impl Frame<'_> {
    pub(super) fn parallel(
        &self,
        start: usize,
        end: usize,
        dst: &mut [Pixel],
        patches: Option<&[super::recolor::Patch]>,
    ) -> Option<Result<()>> {
        let width = self.region.width() as usize;
        let height = self.region.height() as usize;
        // 自动模式下，大片清屏或少数小图元不会仅因窗口大而创建线程。
        let limit = if self.workers == 0 {
            let cost = super::Workload::estimate(
                &self.list.quads[start..end],
                self.layers,
                self.viewport,
                self.region,
            );
            if cost.shaded < 0.06 {
                return None;
            }
            (cost.shaded / 0.20).ceil().clamp(2., 8.) as usize
        } else {
            self.workers
        };
        let available = thread::available_parallelism().map_or(1, usize::from);
        let n = limit
            .min(available)
            .min(height / 32)
            .min(dst.len() / (128 * 1024));
        if n < 2 {
            return None;
        }
        let rows = height.div_ceil(n);
        let draw = |index: usize, pixels: &mut [Pixel]| {
            let top = self.region.top + (index * rows) as u32;
            let region = Region {
                top,
                bottom: top + (pixels.len() / width) as u32,
                ..self.region
            };
            let mut local = super::cache::Cache::default();
            let tile = Frame {
                cache: &mut local,
                workers: 1,
                list: self.list,
                layers: self.layers,
                textures: self.textures,
                effects: self.effects,
                viewport: self.viewport,
                group: self.group,
                region,
            };
            if let Some(parts) = patches {
                return tile.replay(start, end, parts, pixels);
            }
            for i in start..end {
                tile.draw(i, &self.list.quads[i], pixels)?;
            }
            Ok(())
        };
        Some(split(dst, width * rows, draw))
    }
}

// 只分配不重叠的完整行。光栅化与最终编码共用同一套启动失败回退。
pub(super) fn split<T: Send, E: Send>(
    dst: &mut [T],
    chunk_len: usize,
    draw: impl Fn(usize, &mut [T]) -> std::result::Result<(), E> + Sync,
) -> std::result::Result<(), E> {
    let mut chunks = dst.chunks_mut(chunk_len);
    let first = chunks.next().unwrap();
    let tiles: Vec<_> = chunks.map(std::sync::Mutex::new).collect();
    thread::scope(|scope| {
        let mut tasks = Vec::with_capacity(tiles.len());
        for (i, chunk) in tiles.iter().enumerate() {
            // 每块只取一次锁。建线程失败时该块由当前线程执行。
            let run = &draw;
            match thread::Builder::new()
                .spawn_scoped(scope, move || run(i + 1, &mut chunk.lock().unwrap()))
            {
                Ok(handle) => tasks.push(handle),
                Err(_) => draw(i + 1, &mut chunk.lock().unwrap())?,
            }
        }
        draw(0, first)?;
        for task in tasks {
            task.join().unwrap()?;
        }
        Ok(())
    })
}
