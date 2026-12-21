//! 数组只有前 len 项持有 T。转移或移除时先更新所有权边界，再调用可能 panic 的用户代码。
//! 长度与存储标记共用一个对齐单元，在 64 位平台上两个节点编号和可增长数组都只占 24 字节。
use std::fmt;
use std::iter::FusedIterator;
use std::mem::{self, MaybeUninit};
use std::ops::{Deref, DerefMut, Range};
use std::{ptr, slice};

type Slot<T> = MaybeUninit<T>;

enum Storage<T, const N: usize> {
    Local { len: u32, data: [Slot<T>; N] },
    Heap { len: u32, data: Box<[Slot<T>]> },
}

/// 前 N 个元素可以直接保存在数组内部。溢出后保留分配，清空时可复用。
/// 单个数组的元素上限为 u32::MAX，超过上限的增长会 panic。
pub struct InlineVec<T, const N: usize> {
    storage: Storage<T, N>,
}

impl<T, const N: usize> InlineVec<T, N> {
    /// 创建空数组，不分配。
    #[inline]
    pub const fn new() -> Self {
        const { assert!(N <= u32::MAX as usize) };
        Self {
            storage: Storage::Local {
                len: 0,
                data: [const { Slot::uninit() }; N],
            },
        }
    }

    /// 已知元素数时只申请需要的空间。
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        if capacity <= N {
            Self::new()
        } else {
            assert!(capacity <= u32::MAX as usize, "数组过长");
            Self {
                storage: Storage::Heap {
                    len: 0,
                    data: Box::new_uninit_slice(capacity),
                },
            }
        }
    }

    /// 用同一个值的副本建立数组。
    pub fn from_elem(value: T, len: usize) -> Self
    where
        T: Clone,
    {
        let mut out = Self::with_capacity(len);
        out.resize(len, value);
        out
    }

    /// 已存入的元素数。
    #[inline]
    pub fn len(&self) -> usize {
        match &self.storage {
            Storage::Local { len, .. } | Storage::Heap { len, .. } => *len as usize,
        }
    }

    /// 是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 是否已转到堆上。
    #[inline]
    pub fn is_heap_allocated(&self) -> bool {
        matches!(self.storage, Storage::Heap { .. })
    }

    /// 无需再次分配可存放的元素数。
    #[inline]
    pub fn capacity(&self) -> usize {
        self.slots().len()
    }

    #[inline]
    fn slots(&self) -> &[Slot<T>] {
        match &self.storage {
            Storage::Local { data, .. } => data,
            Storage::Heap { data, .. } => data,
        }
    }

    #[inline]
    fn parts(&mut self) -> (&mut u32, &mut [Slot<T>]) {
        match &mut self.storage {
            Storage::Local { len, data } => (len, data),
            Storage::Heap { len, data } => (len, data),
        }
    }

    /// 已初始化的连续元素。
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: 前 len 个槽已经初始化，MaybeUninit<T> 的大小和对齐均与 T 相同。
        unsafe { slice::from_raw_parts(self.slots().as_ptr().cast(), self.len()) }
    }

    /// 已初始化的连续元素，独占访问。
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        let (len, slots) = self.parts();
        // SAFETY: 前 len 项均已初始化，独占借用期间不会扩容或移动存储。
        unsafe { slice::from_raw_parts_mut(slots.as_mut_ptr().cast(), *len as usize) }
    }

    /// 确保还能放入 additional 个元素。
    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        if additional > self.capacity() - self.len() {
            let required = self.len().checked_add(additional).expect("数组过长");
            self.grow(required.max(self.capacity().saturating_mul(2).min(u32::MAX as usize)));
        }
    }

    /// 已知最终长度时只补足所需容量。
    pub fn reserve_exact(&mut self, additional: usize) {
        if additional > self.capacity() - self.len() {
            self.grow(self.len().checked_add(additional).expect("数组过长"));
        }
    }

    #[cold]
    fn grow(&mut self, capacity: usize) {
        assert!(capacity <= u32::MAX as usize, "数组过长");
        let len = self.len();
        let mut data = Box::<[T]>::new_uninit_slice(capacity);
        // SAFETY: 新旧缓冲独立且都至少有 len 个槽。旧缓冲存放 MaybeUninit，
        // 替换后只释放存储，元素的析构责任随之移交给新缓冲。
        unsafe { ptr::copy_nonoverlapping(self.slots().as_ptr(), data.as_mut_ptr(), len) };
        self.storage = Storage::Heap {
            len: len as u32,
            data,
        };
    }

    /// 追加一个元素。
    #[inline]
    pub fn push(&mut self, value: T) {
        self.reserve(1);
        let (len, slots) = self.parts();
        slots[*len as usize].write(value);
        *len += 1;
    }

    /// 弹出最后一个元素。
    pub fn pop(&mut self) -> Option<T> {
        let (len, slots) = self.parts();
        *len = len.checked_sub(1)?;
        // SAFETY: 原最后一项已初始化且不再属于数组。
        Some(unsafe { slots[*len as usize].assume_init_read() })
    }

    /// 在 index 处插入，后续元素右移。
    #[inline]
    pub fn insert(&mut self, index: usize, value: T) {
        assert!(index <= self.len(), "插入位置越界");
        self.reserve(1);
        let (len, slots) = self.parts();
        let n = *len as usize;
        if index < n {
            // SAFETY: 已预留一个空位，右移的区间均在数组内。copy 允许重叠，
            // 接着直接用新值覆盖原位置，移动过的元素只析构一次。
            unsafe {
                let at = slots.as_mut_ptr().add(index);
                ptr::copy(at, at.add(1), n - index);
            }
        }
        slots[index].write(value);
        *len += 1;
    }

    /// 删除 index 处的元素，保持其余元素顺序。
    pub fn remove(&mut self, index: usize) -> T {
        assert!(index < self.len(), "删除位置越界");
        let (len, slots) = self.parts();
        *len -= 1;
        // SAFETY: index 是原先有效的槽，读走后把后续元素左移一格。
        // 原来的末槽已经排除在析构范围外，末项后的一端指针只用于零长复制。
        unsafe {
            let at = slots.as_mut_ptr().add(index);
            let removed = (*at).assume_init_read();
            ptr::copy(at.add(1), at, *len as usize - index);
            removed
        }
    }

    /// 用末项填入被移除的位置。
    pub fn swap_remove(&mut self, index: usize) -> T {
        let n = self.len();
        assert!(index < n, "删除位置越界");
        self.swap(index, n - 1);
        self.pop().unwrap()
    }

    /// 仅保留满足条件的元素，保持顺序。
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let data = self.as_mut_slice();
        let mut write = 0;
        for read in 0..data.len() {
            if keep(&data[read]) {
                if write != read {
                    data.swap(write, read);
                }
                write += 1;
            }
        }
        self.truncate(write);
    }

    /// 缩短至指定长度，保留容量。
    pub fn truncate(&mut self, new_len: usize) {
        let (len, slots) = self.parts();
        let old = *len as usize;
        if new_len >= old {
            return;
        }
        *len = new_len as u32;
        // SAFETY: 尾段已初始化，且在运行析构函数前已从所有权范围中摘除。
        unsafe { drop_slots(&mut slots[new_len..old]) };
    }

    /// 删除全部元素，保留容量。
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// 调整长度，需要填充时复制 value。
    pub fn resize(&mut self, len: usize, value: T)
    where
        T: Clone,
    {
        if len <= self.len() {
            self.truncate(len);
        } else {
            self.extend(std::iter::repeat_n(value, len - self.len()));
        }
    }

    /// 追加切片中的元素。
    pub fn extend_from_slice(&mut self, values: &[T])
    where
        T: Clone,
    {
        self.extend(values.iter().cloned());
    }

    /// 转换为标准向量，堆上的数据直接转交。
    pub fn into_vec(self) -> Vec<T> {
        if !self.is_heap_allocated() {
            return self.into_iter().collect();
        }
        let Storage::Heap { len, data } = self.take_storage() else {
            unreachable!()
        };
        let capacity = data.len();
        // SAFETY: Box 使用全局分配器，数组长度就是原分配容量。
        // MaybeUninit<T> 与 T 布局相同，前 len 个元素有效，所有权仅转交一次。
        unsafe { Vec::from_raw_parts(Box::into_raw(data).cast::<T>(), len as usize, capacity) }
    }

    fn take_storage(mut self) -> Storage<T, N> {
        mem::replace(
            &mut self.storage,
            Storage::Local {
                len: 0,
                data: [const { Slot::uninit() }; N],
            },
        )
    }
}

// SAFETY: 调用者需保证整个区间均已初始化，且不会再读或析构该区间。
unsafe fn drop_slots<T>(slots: &mut [Slot<T>]) {
    if mem::needs_drop::<T>() {
        // SAFETY: 来自调用者的独占初始化范围，布局相同。切片析构处理部分 panic。
        unsafe {
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
                slots.as_mut_ptr().cast::<T>(),
                slots.len(),
            ))
        };
    }
}

impl<T, const N: usize> Drop for InlineVec<T, N> {
    fn drop(&mut self) {
        if mem::needs_drop::<T>() {
            self.clear();
        }
    }
}

impl<T, const N: usize> Default for InlineVec<T, N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T, const N: usize> Deref for InlineVec<T, N> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}
impl<T, const N: usize> DerefMut for InlineVec<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}
impl<T: fmt::Debug, const N: usize> fmt::Debug for InlineVec<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}
impl<T: Clone, const N: usize> Clone for InlineVec<T, N> {
    fn clone(&self) -> Self {
        self.iter().cloned().collect()
    }
}
impl<T: PartialEq, const N: usize> PartialEq for InlineVec<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}
impl<T: Eq, const N: usize> Eq for InlineVec<T, N> {}
impl<T, const N: usize> Extend<T> for InlineVec<T, N> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let it = iter.into_iter();
        self.reserve(it.size_hint().0);
        for item in it {
            self.push(item);
        }
    }
}
impl<T, const N: usize> FromIterator<T> for InlineVec<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut out = Self::with_capacity(iter.size_hint().0);
        for v in iter {
            out.push(v);
        }
        out
    }
}
impl<'a, T, const N: usize> IntoIterator for &'a InlineVec<T, N> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<'a, T, const N: usize> IntoIterator for &'a mut InlineVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// 按值取走元素。迭代器提前结束时只析构尚未交出的部分。
pub struct IntoIter<T, const N: usize> {
    vec: InlineVec<T, N>,
    remaining: Range<usize>,
}
impl<T, const N: usize> IntoIterator for InlineVec<T, N> {
    type Item = T;
    type IntoIter = IntoIter<T, N>;
    fn into_iter(mut self) -> Self::IntoIter {
        let remaining = 0..self.len();
        *self.parts().0 = 0;
        IntoIter {
            vec: self,
            remaining,
        }
    }
}
impl<T, const N: usize> Iterator for IntoIter<T, N> {
    type Item = T;
    #[inline]
    fn next(&mut self) -> Option<T> {
        let i = self.remaining.next()?;
        // SAFETY: remaining 只覆盖初始化的槽，取出的下标不会再迭代或析构。
        Some(unsafe { self.vec.slots()[i].assume_init_read() })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}
impl<T, const N: usize> DoubleEndedIterator for IntoIter<T, N> {
    #[inline]
    fn next_back(&mut self) -> Option<T> {
        let i = self.remaining.next_back()?;
        // SAFETY: 和 next 共用同一范围，已经取出的槽不会重复访问。
        Some(unsafe { self.vec.slots()[i].assume_init_read() })
    }
}
impl<T, const N: usize> Drop for IntoIter<T, N> {
    fn drop(&mut self) {
        // SAFETY: 创建迭代器时原数组已清空长度，remaining 独占未交出的部分。
        unsafe { drop_slots(&mut self.vec.parts().1[self.remaining.clone()]) };
    }
}
impl<T, const N: usize> ExactSizeIterator for IntoIter<T, N> {}
impl<T, const N: usize> FusedIterator for IntoIter<T, N> {}
