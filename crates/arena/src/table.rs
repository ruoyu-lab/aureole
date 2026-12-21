use super::{Id, Index, IndexMut, NonZeroU32, PhantomData};

const PAGE: usize = 32;
type Cell<T> = Option<(NonZeroU32, T)>;
type Page<T> = Box<[Cell<T>]>;

/// 按主表编号分页的附表。只为实际使用的页分配值空间，按槽位顺序迭代。
/// 主表删除时由调用方同步删除附表记录，写入前也由调用方检查主表存活性。
pub struct Table<K, T> {
    pages: Vec<Option<Page<T>>>,
    marker: PhantomData<fn() -> K>,
}

impl<K, T> Default for Table<K, T> {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            marker: PhantomData,
        }
    }
}

impl<Tag, T> Table<Id<Tag>, T> {
    /// 空附表不分配内存。
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn cell_mut(&mut self, index: usize) -> Option<&mut Cell<T>> {
        let page = self.pages.get_mut(index / PAGE)?.as_mut()?;
        Some(&mut page[index % PAGE])
    }

    #[cold]
    fn allocate(&mut self, page: usize) {
        if page >= self.pages.len() {
            self.pages.resize_with(page + 1, || None);
        }
        let mut cells = Vec::with_capacity(PAGE);
        cells.resize_with(PAGE, || None);
        self.pages[page] = Some(cells.into_boxed_slice());
    }

    #[inline]
    fn writable(&mut self, id: &Id<Tag>) -> Option<&mut Cell<T>> {
        if id.slot == u32::MAX {
            return None;
        }
        let index = id.index();
        if self.pages.get(index / PAGE).is_none_or(Option::is_none) {
            self.allocate(index / PAGE);
        }
        let cell = self.cell_mut(index)?;
        if cell
            .as_ref()
            .is_some_and(|(generation, _)| *generation > id.generation)
        {
            return None;
        }
        Some(cell)
    }

    /// 存入附表，返回同代的旧值。较旧的编号不能覆盖新代。
    #[inline]
    pub fn insert(&mut self, id: Id<Tag>, value: T) -> Option<T> {
        let cell = self.writable(&id)?;
        let (generation, old) = cell.replace((id.generation, value))?;
        (generation == id.generation).then_some(old)
    }

    /// 借用同代记录，缺失时以默认值初始化。无效编号或比表内更旧的编号返回 None。
    pub fn get_or_default(&mut self, id: Id<Tag>) -> Option<&mut T>
    where
        T: Default,
    {
        let cell = self.writable(&id)?;
        if cell
            .as_ref()
            .is_some_and(|(generation, _)| *generation != id.generation)
        {
            *cell = None;
        }
        Some(&mut cell.get_or_insert_with(|| (id.generation, T::default())).1)
    }

    /// 读取同一代节点的附加数据。
    #[inline]
    pub fn get(&self, id: Id<Tag>) -> Option<&T> {
        let index = id.index();
        let page = self.pages.get(index / PAGE)?.as_ref()?;
        let (generation, value) = page[index % PAGE].as_ref()?;
        (*generation == id.generation).then_some(value)
    }

    /// 修改同一代节点的附加数据。
    #[inline]
    pub fn get_mut(&mut self, id: Id<Tag>) -> Option<&mut T> {
        let (generation, value) = self.cell_mut(id.index())?.as_mut()?;
        (*generation == id.generation).then_some(value)
    }

    /// 是否存在同代记录。
    pub fn contains_key(&self, id: Id<Tag>) -> bool {
        self.get(id).is_some()
    }

    /// 仅删除同代记录。
    pub fn remove(&mut self, id: Id<Tag>) -> Option<T> {
        let cell = self.cell_mut(id.index())?;
        if cell.as_ref()?.0 != id.generation {
            return None;
        }
        cell.take().map(|(_, value)| value)
    }

    /// 清空记录并保留页供下一帧复用。
    pub fn clear(&mut self) {
        for page in self.pages.iter_mut().flatten() {
            page.fill_with(|| None);
        }
    }

    /// 按槽位顺序遍历记录。
    pub fn iter(&self) -> impl Iterator<Item = (Id<Tag>, &T)> {
        self.pages
            .iter()
            .enumerate()
            .filter_map(|(p, page)| Some((p, page.as_ref()?)))
            .flat_map(|(p, page)| {
                page.iter().enumerate().filter_map(move |(i, cell)| {
                    let (generation, value) = cell.as_ref()?;
                    Some((Id::new((p * PAGE + i + 1) as u32, *generation), value))
                })
            })
    }

    /// 按槽位顺序遍历有记录的编号。
    pub fn keys(&self) -> impl Iterator<Item = Id<Tag>> {
        self.iter().map(|(id, _)| id)
    }
}

impl<Tag, T> Index<Id<Tag>> for Table<Id<Tag>, T> {
    type Output = T;

    fn index(&self, id: Id<Tag>) -> &T {
        self.get(id).expect("节点没有附加数据")
    }
}

impl<Tag, T> IndexMut<Id<Tag>> for Table<Id<Tag>, T> {
    fn index_mut(&mut self, id: Id<Tag>) -> &mut T {
        self.get_mut(id).expect("节点没有附加数据")
    }
}
