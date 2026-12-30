//! Aureole 的节点存储。主表分配编号，附表按同一编号存储可选数据。
//! 编号在各自的主表内有效。用不同的标记类型隔开元素、布局和响应式节点。

#![forbid(unsafe_code)]

use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::ops::{Index, IndexMut};

mod table;
pub use table::Table;

// 高四位留给合成图层和无障碍虚拟节点。代数从 1 开始，每次复用加 2。
const MAX_GENERATION: u32 = 0x0fff_ffff;

/// 节点编号。Tag 是主表的标记类型，编号和 `Option<Id>` 都只占八字节。
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub struct Id<Tag> {
    slot: u32,
    generation: NonZeroU32,
    marker: PhantomData<fn() -> Tag>,
}

impl<Tag> Copy for Id<Tag> {}

impl<Tag> Clone for Id<Tag> {
    fn clone(&self) -> Self { *self }
}

impl<Tag> Id<Tag> {
    fn new(slot: u32, generation: NonZeroU32) -> Self {
        Self {
            slot,
            generation,
            marker: PhantomData,
        }
    }

    /// 显示列表、无障碍和检查器共用的稳定编码。
    #[inline]
    pub fn raw(&self) -> u64 {
        (u64::from(self.generation.get()) << 32) | u64::from(self.slot)
    }

    /// 解码外部编号。保留位、空槽和非法代数得到无效编号，存活性仍由主表检查。
    #[inline]
    pub fn from_raw(raw: u64) -> Self {
        let slot = raw as u32;
        let generation = (raw >> 32) as u32;
        if slot == 0 || slot == u32::MAX || generation > MAX_GENERATION || generation & 1 == 0 {
            return Self::default();
        }
        Self::new(slot, NonZeroU32::new(generation).unwrap())
    }

    /// 从 1 开始的槽位，仅用于存活期内的临时索引。
    #[inline]
    pub fn slot(&self) -> usize {
        self.slot as usize
    }

    #[inline]
    fn index(&self) -> usize {
        self.slot() - 1
    }
}

impl<Tag> Default for Id<Tag> {
    fn default() -> Self {
        Self::new(u32::MAX, NonZeroU32::MIN)
    }
}

impl<Tag> std::hash::Hash for Id<Tag> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.raw());
    }
}

impl<Tag> fmt::Debug for Id<Tag> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.slot == u32::MAX {
            return f.write_str("NodeId(null)");
        }
        write!(f, "NodeId({}v{})", self.slot, self.generation)
    }
}

struct Slot<T> {
    value: Option<T>,
    generation: NonZeroU32,
    next: u32,
}

/// 连续存放热数据，空槽串成后进先出的链表。删除不会改变其他节点的编号。
pub struct Arena<K, T> {
    slots: Vec<Slot<T>>,
    free: u32,
    len: u32,
    marker: PhantomData<fn() -> K>,
}

impl<K, T> Default for Arena<K, T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: 0,
            len: 0,
            marker: PhantomData,
        }
    }
}

impl<Tag, T> Arena<Id<Tag>, T> {
    /// 建空表，第一次插入时分配。
    pub fn new() -> Self {
        Self::default()
    }

    /// 存活的节点数。
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// 是否没有存活节点。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 以槽位直接索引的临时表所需的长度，不含主表为扩容预留的空间。
    pub fn slot_bound(&self) -> usize {
        self.slots.len() + 1
    }

    /// 按即将批量插入的节点数预留连续空间。已有空槽优先使用，不改变任何编号。
    pub fn reserve_batch(&mut self, additional: usize) {
        let total = self
            .len()
            .checked_add(additional)
            .expect("批量节点数超出范围");
        self.slots
            .reserve_exact(total.saturating_sub(self.slots.len()));
    }

    /// 存入节点，分配新编号。编号空间耗尽时会 panic。
    #[inline]
    pub fn insert(&mut self, value: T) -> Id<Tag> {
        self.insert_with(|_| value)
    }

    /// 用即将分配的编号构造值。构造中断时不占用槽位，不要从失败的构造中保留编号。
    #[inline]
    pub fn insert_with(&mut self, make: impl FnOnce(Id<Tag>) -> T) -> Id<Tag> {
        let id = if self.free == 0 {
            let slot = self.slot_bound() as u32;
            assert_ne!(slot, u32::MAX, "节点编号耗尽");
            let id = Id::new(slot, NonZeroU32::MIN);
            let value = make(id);
            self.slots.push(Slot { value: Some(value), generation: NonZeroU32::MIN, next: 0 });
            id
        } else {
            let slot = self.free;
            let entry = &mut self.slots[slot as usize - 1];
            let id = Id::new(slot, entry.generation);
            entry.value = Some(make(id));
            self.free = entry.next;
            id
        };
        self.len += 1;
        id
    }

    /// 删除节点并立即使旧编号失效。代数用尽的槽永久退出复用。
    #[inline]
    pub fn remove(&mut self, id: Id<Tag>) -> Option<T> {
        let entry = self.slots.get_mut(id.index())?;
        if entry.generation != id.generation {
            return None;
        }
        let value = entry.value.take()?;
        self.len -= 1;
        if entry.generation.get() < MAX_GENERATION {
            entry.generation = entry.generation.checked_add(2).unwrap();
            entry.next = self.free;
            self.free = id.slot;
        }
        Some(value)
    }

    /// 此编号对应的节点还在表中。
    #[inline]
    pub fn contains_key(&self, id: Id<Tag>) -> bool {
        self.get(id).is_some()
    }

    /// 按编号读取存活节点。
    #[inline]
    pub fn get(&self, id: Id<Tag>) -> Option<&T> {
        let entry = self.slots.get(id.index())?;
        if entry.generation != id.generation {
            return None;
        }
        entry.value.as_ref()
    }

    /// 按编号修改存活节点。
    #[inline]
    pub fn get_mut(&mut self, id: Id<Tag>) -> Option<&mut T> {
        let entry = self.slots.get_mut(id.index())?;
        if entry.generation != id.generation {
            return None;
        }
        entry.value.as_mut()
    }

    /// 按槽位顺序遍历存活节点。
    pub fn iter(&self) -> impl Iterator<Item = (Id<Tag>, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, entry)| {
            Some((
                Id::new(i as u32 + 1, entry.generation),
                entry.value.as_ref()?,
            ))
        })
    }

    /// 按槽位顺序遍历存活编号。
    pub fn keys(&self) -> impl Iterator<Item = Id<Tag>> {
        self.iter().map(|(id, _)| id)
    }
}

impl<Tag, T> Index<Id<Tag>> for Arena<Id<Tag>, T> {
    type Output = T;

    fn index(&self, id: Id<Tag>) -> &T {
        self.get(id).expect("节点已失效")
    }
}

impl<Tag, T> IndexMut<Id<Tag>> for Arena<Id<Tag>, T> {
    fn index_mut(&mut self, id: Id<Tag>) -> &mut T {
        self.get_mut(id).expect("节点已失效")
    }
}
