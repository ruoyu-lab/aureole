//! 大型工作表。固定格宽与行高，两个方向都只挂载可见区域和邻近格子。
//! 数据源接收排序、筛选与展开状态，返回有稳定行键的矩形。未加载的值不会被当作空字符串写回。
use crate::{TableError, TableSort, table::clipboard};
use aureole_core::accessibility::Role;
use aureole_core::{
    Document, Edit, Element, LocalTask, ScrollHandle, rect, scroll, spawn_local, text,
};
use reactive::{Effect, Memo, Scope, Signal, batch, memo, signal};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

const HEIGHT: usize = 32;
const WIDTH: usize = 8;
const CACHED: usize = 32;
type Tile = [usize; 2];
type Key = (u64, usize);
type Overlay = BTreeMap<Key, String>;

/// 排序与分组由数据源统一处理，避免只在已加载区域内排序。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// 排序键和方向。
    pub sort: Option<TableSort>,
    /// 筛选条件。
    pub filter: String,
    /// 已展开的分组或父行的稳定标识。
    pub expanded: BTreeSet<u64>,
    /// 列组展开或重排后的稳定列号。空列表表示直接使用显示列号。
    pub columns: Vec<usize>,
}

impl Query {
    /// 将请求里的显示列号转换为稳定列号。
    pub fn column(&self, index: usize) -> usize {
        if self.columns.is_empty() {
            index
        } else {
            self.columns[index]
        }
    }
}

/// 一次按需加载。下标从零起，区间不含末端。
#[derive(Clone, Debug)]
pub struct Request {
    /// 需要的行。
    pub rows: Range<usize>,
    /// 需要的列。
    pub columns: Range<usize>,
    /// 发出请求时的查询快照。
    pub query: Arc<Query>,
}

/// 数据源返回的一行。不同分块中的同一条记录必须返回相同的键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// 业务主键，不随排序、筛选变化。
    pub id: u64,
    /// 仅本次请求范围内的值，按列升序排列。
    pub cells: Vec<String>,
}

/// 给分组的行或列生成索引，按前序返回可见键和深度。只对展开项访问子节点。
pub fn tree_axis(
    roots: Vec<u64>,
    expanded: &BTreeSet<u64>,
    mut children: impl FnMut(u64) -> Vec<u64>,
) -> Vec<(u64, usize)> {
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().rev().map(|id| (id, 0)).collect();
    let mut rows = Vec::new();
    while let Some((id, depth)) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        rows.push((id, depth));
        if expanded.contains(&id) {
            pending.extend(children(id).into_iter().rev().map(|key| (key, depth + 1)));
        }
    }
    rows
}

struct Patch(Vec<(Key, Option<String>)>);
impl Edit<Overlay> for Patch {
    fn apply(mut self, target: &mut Overlay) -> Self {
        for (key, value) in &mut self.0 {
            *value = match value.take() {
                Some(v) => target.insert(*key, v),
                None => target.remove(key),
            };
        }
        self.0.reverse();
        self
    }
}

type Page = Result<Vec<Row>, String>;
#[derive(Default)]
struct Cache {
    generation: u64,
    clock: u64,
    tiles: BTreeMap<Tile, (u64, Page)>,
    loading: BTreeMap<Tile, LocalTask>,
}

impl Cache {
    fn row(&self, [r, c]: Tile) -> Option<&Row> {
        self.tiles
            .get(&[r / HEIGHT, c / WIDTH])?
            .1
            .as_ref()
            .ok()?
            .get(r % HEIGHT)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Region {
    rows: Range<usize>,
    columns: Range<usize>,
}

fn visible(offset: f32, size: f32, unit: f32, len: usize) -> Range<usize> {
    if size <= 0. || len == 0 {
        return 0..0;
    }
    let start = (offset.max(0.) / unit).floor() as usize;
    let end = ((offset + size).max(0.) / unit).ceil() as usize;
    start.saturating_sub(1).min(len)..end.saturating_add(1).min(len)
}

fn blocks(r: &Range<usize>, step: usize, len: usize) -> Range<usize> {
    if r.is_empty() {
        return 0..0;
    }
    (r.start / step).saturating_sub(1)..(r.end.div_ceil(step) + 1).min(len.div_ceil(step))
}

/// 一张工作表的控制器，和创建它的作用域同寿命。一个控制器连接一个滚动视口。
#[derive(Clone, Copy)]
pub struct Sheet {
    shape: Signal<[usize; 2]>,
    cell: [f32; 2],
    viewport: ScrollHandle,
    query: Signal<Arc<Query>>,
    generation: Signal<u64>,
    region: Memo<Region>,
    cache: Signal<Cache>,
    edits: Document<Overlay, Patch>,
}

impl Sheet {
    /// 创建工作表。shape 为行数和列数，cell 为逻辑格宽和行高。加载回调在主线程轮询，不要在里面阻塞。
    pub fn new<F: Future<Output = Result<Vec<Row>, String>> + 'static>(
        shape: [usize; 2],
        cell: [f32; 2],
        load: impl Fn(Request) -> F + 'static,
    ) -> Self {
        assert!(
            cell.into_iter().all(|v| v.is_finite() && v >= 1.),
            "需要有效的格宽和行高"
        );
        let shape = signal(shape);
        let viewport = ScrollHandle::new();
        let region = memo(move || {
            let [x, y] = viewport.offset();
            let [w, h] = viewport.viewport_size();
            let [rows, columns] = shape.get();
            Region {
                rows: visible(y, h, cell[1], rows),
                columns: visible(x, w, cell[0], columns),
            }
        });
        let sheet = Self {
            shape,
            cell,
            viewport,
            region,
            query: signal(Arc::default()),
            generation: signal(0),
            cache: signal(Cache::default()),
            edits: Document::new(Overlay::new(), 64),
        };
        let tasks = Scope::new();
        let load = Rc::new(load);
        let pages = memo(move || {
            let area = sheet.region.get();
            let [rows, cols] = shape.get();
            Region {
                rows: blocks(&area.rows, HEIGHT, rows),
                columns: blocks(&area.columns, WIDTH, cols),
            }
        });
        Effect::new(move || {
            let area = pages.get();
            let [rows, cols] = shape.get();
            let generation = sheet.generation.get();
            let query = sheet.query.get();
            let mut wanted = BTreeSet::new();
            for r in area.rows {
                for c in area.columns.clone() {
                    wanted.insert([r, c]);
                }
            }
            let mut cancel = Vec::new();
            let mut missing = Vec::new();
            sheet.cache.update(|cache| {
                if cache.generation != generation {
                    cache.generation = generation;
                    cache.tiles.clear();
                    cancel.extend(std::mem::take(&mut cache.loading).into_values());
                }
                cache.loading.retain(|key, task| {
                    if wanted.contains(key) {
                        true
                    } else {
                        cancel.push(*task);
                        false
                    }
                });
                cache.clock += 1;
                for tile in &wanted {
                    if let Some((last, _)) = cache.tiles.get_mut(tile) {
                        *last = cache.clock;
                    } else if !cache.loading.contains_key(tile) {
                        missing.push(*tile);
                    }
                }
                let keep = CACHED.max(wanted.len());
                while cache.tiles.len() + cache.loading.len() + missing.len() > keep {
                    let Some(key) = cache
                        .tiles
                        .iter()
                        .filter(|(k, _)| !wanted.contains(*k))
                        .min_by_key(|(_, v)| v.0)
                        .map(|(k, _)| *k)
                    else {
                        break;
                    };
                    cache.tiles.remove(&key);
                }
            });
            for task in cancel {
                task.cancel();
            }
            // 不把请求挂在每次滚动都会重跑的副作用上，重叠部分继续使用原任务。
            let pending = missing
                .into_iter()
                .map(|[r, c]| {
                    let request = Request {
                        rows: r * HEIGHT..(r + 1).saturating_mul(HEIGHT).min(rows),
                        columns: c * WIDTH..(c + 1).saturating_mul(WIDTH).min(cols),
                        query: query.clone(),
                    };
                    let (height, width) = (request.rows.len(), request.columns.len());
                    let load = load.clone();
                    let task = tasks.run(|| {
                        spawn_local(async move {
                            let page = load(request).await.and_then(|data| {
                                let mut seen = BTreeSet::new();
                                if data.len() != height
                                    || data
                                        .iter()
                                        .any(|row| row.cells.len() != width || !seen.insert(row.id))
                                {
                                    Err("数据源返回的行列数或行键无效".into())
                                } else {
                                    Ok(data)
                                }
                            });
                            sheet.cache.update(|cache| {
                                if cache.generation == generation
                                    && cache.loading.remove(&[r, c]).is_some()
                                {
                                    cache.tiles.insert([r, c], (cache.clock, page));
                                }
                            });
                        })
                    });
                    ([r, c], task)
                })
                .collect::<Vec<_>>();
            if !pending.is_empty() {
                sheet.cache.update(|c| c.loading.extend(pending));
            }
        });
        sheet
    }

    /// 重新查询并更新展平后的行列数，丢弃旧分块、未完成的请求和错误。编辑记录通过稳定键保留。
    pub fn reload(self, shape: [usize; 2], query: Query) -> Result<(), TableError> {
        if !query.columns.is_empty()
            && (query.columns.len() != shape[1]
                || query.columns.iter().collect::<BTreeSet<_>>().len() != shape[1])
        {
            return Err(TableError::OutOfBounds);
        }
        batch(|| {
            self.shape.set(shape);
            self.query.set(Arc::new(query));
            self.generation.update(|v| *v += 1);
            self.viewport.jump_to(0., 0.);
        });
        Ok(())
    }

    /// 控制当前滚动位置。
    pub fn viewport(self) -> ScrollHandle {
        self.viewport
    }

    /// 已缓存与正在加载的分块数。
    pub fn blocks(self) -> [usize; 2] {
        self.cache.with(|c| [c.tiles.len(), c.loading.len()])
    }

    /// 读取已加载的值，未加载时返回 None。
    pub fn value(self, row: usize, col: usize) -> Option<String> {
        self.cache.with(|cache| {
            let data = cache.row([row, col])?;
            data.cells.get(col % WIDTH)?;
            Some(self.edits.with(|map| {
                map.get(&(data.id, self.query.with_untracked(|q| q.column(col))))
                    .unwrap_or(&data.cells[col % WIDTH])
                    .clone()
            }))
        })
    }

    /// 查询单元格所在分块的加载错误。
    pub fn error(self, row: usize, col: usize) -> Option<String> {
        self.cache.with(|c| {
            c.tiles
                .get(&[row / HEIGHT, col / WIDTH])?
                .1
                .as_ref()
                .err()
                .cloned()
        })
    }

    /// 读取按稳定行键和列号保存的改动，交给应用提交到业务数据源。
    pub fn changes<T>(self, read: impl FnOnce(&BTreeMap<(u64, usize), String>) -> T) -> T {
        self.edits.with(read)
    }

    /// 将一个当前已加载的单元格作为独立的一次编辑，正文无需 CSV 转义。
    pub fn set_cell(self, row: usize, column: usize, value: String) -> Result<(), TableError> {
        let id = self
            .cache
            .with_untracked(|c| c.row([row, column]).map(|r| r.id))
            .ok_or(TableError::OutOfBounds)?;
        if column >= self.shape.get_untracked()[1] {
            return Err(TableError::OutOfBounds);
        }
        let key = self.query.with_untracked(|q| q.column(column));
        self.edits.transaction("编辑单元格", |tx| {
            tx.apply(Patch(vec![((id, key), Some(value))]))
        });
        Ok(())
    }

    /// 从指定原点导入一个矩形。整批校验完成后一次提交，一步撤销。仅允许修改已加载的格子。
    pub fn paste_csv(
        self,
        [row, col]: [usize; 2],
        csv: &str,
        mut validate: impl FnMut(u64, usize, &str) -> Result<(), String>,
    ) -> Result<(), TableError> {
        let [h, w] = self.shape.get_untracked();
        let input = clipboard::parse(',', csv, h.saturating_sub(row), w.saturating_sub(col))?;
        let mut patch = Vec::new();
        for (y, line) in input.into_iter().enumerate() {
            for (x, v) in line.into_iter().enumerate() {
                let [r, c] = [row + y, col + x];
                let id = self
                    .cache
                    .with_untracked(|cache| cache.row([r, c]).map(|r| r.id))
                    .ok_or(TableError::OutOfBounds)?;
                let key = self.query.with_untracked(|q| q.column(c));
                validate(id, key, &v).map_err(|message| TableError::InvalidValue {
                    row: r,
                    column: c,
                    message,
                })?;
                patch.push(((id, key), Some(v)));
            }
        }
        self.edits
            .transaction("导入工作表", |tx| tx.apply(Patch(patch)));
        Ok(())
    }

    /// 导出已加载的矩形范围，正确转义逗号、双引号与换行。
    pub fn csv(self, rows: Range<usize>, columns: Range<usize>) -> Result<String, TableError> {
        let [h, w] = self.shape.get_untracked();
        if rows.is_empty() || columns.is_empty() || rows.end > h || columns.end > w {
            return Err(TableError::OutOfBounds);
        }
        let mut out = String::new();
        for r in rows.clone() {
            if r != rows.start {
                out.push_str("\r\n");
            }
            for c in columns.clone() {
                if c != columns.start {
                    out.push(',');
                }
                clipboard::field(
                    ',',
                    &mut out,
                    &self.value(r, c).ok_or(TableError::OutOfBounds)?,
                );
            }
        }
        Ok(out)
    }

    /// 撤销一批本地编辑。
    pub fn undo(self) -> bool {
        self.edits.undo()
    }
    /// 重做一批本地编辑。
    pub fn redo(self) -> bool {
        self.edits.redo()
    }

    /// 生成默认文字工作表。具体样式和编辑器可用 [Self::view_with] 自定义。
    pub fn view(self) -> Element {
        self.view_with(move |r, c| {
            text(move || {
                self.value(r, c).unwrap_or_else(|| {
                    if self.error(r, c).is_some() {
                        "!".into()
                    } else {
                        "…".into()
                    }
                })
            })
        })
    }

    /// 为可见格子构建自定义内容。用响应式闭包读取 [Self::value]，相邻帧保留键相同的格子。
    pub fn view_with(self, cell: impl Fn(usize, usize) -> Element + 'static) -> Element {
        let [w, h] = self.cell;
        let surface = rect()
            .width(move || self.shape.get()[1] as f32 * w)
            .height(move || self.shape.get()[0] as f32 * h)
            .each(
                move || {
                    let area = self.region.get();
                    area.rows
                        .flat_map(|r| area.columns.clone().map(move |c| [r, c]))
                        .collect()
                },
                |id| *id,
                move |[r, c]| {
                    rect()
                        .position(c as f32 * w, r as f32 * h)
                        .size(w, h)
                        .clip(true)
                        .accessibility_role(Role::Cell)
                        .accessibility_grid_position([r, c])
                        .child(cell(r, c))
                },
            );
        scroll(surface)
            .scroll_handle(self.viewport)
            .accessibility_role(Role::Table)
            .accessibility_grid_size(move || self.shape.get())
    }
}
