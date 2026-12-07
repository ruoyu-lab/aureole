//! 动态子元素：按 key 增量更新的列表（`each`）、条件显示（`child_when`）、按 key 换一份内容（`child_keyed`）。

use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

use reactive::{Effect, Scope, signal, untracked};

use crate::element::{Origin, View};
use crate::tree::{self, NodeId, TreeRef};

/// 挂载后由一个副作用维护的一组子元素
pub(crate) trait Dynamic {
    /// 挂到 `parent` 的第 `slot` 个子元素位置上
    fn mount(self: Box<Self>, tree: &TreeRef, parent: NodeId, slot: usize);
}

pub(crate) struct Each<I, K, V> {
    pub items: I,
    pub key: K,
    pub view: V,
    /// 调用 `each` 的地方：每一项是控件这类视图时，开发工具显示的源码位置
    pub origin: Origin,
    /// `each` 还是 `child_when`（开发工具显示）
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub what: &'static str,
}

impl<T, Key, I, K, V, R> Dynamic for Each<I, K, V>
where
    T: 'static,
    Key: Eq + Hash + 'static,
    I: Fn() -> Vec<T> + 'static,
    K: Fn(&T) -> Key + 'static,
    V: Fn(T) -> R + 'static,
    R: View,
{
    fn mount(self: Box<Self>, tree: &TreeRef, parent: NodeId, slot: usize) {
        let Each { items, key, view, origin, what } = *self;
        #[cfg(feature = "inspect")]
        if let Some(location) = origin.location() {
            tree.borrow_mut().note_group(parent, slot, what, location);
        }
        #[cfg(not(feature = "inspect"))]
        let _ = what;
        // 每一项的作用域都挂在这个作用域下，而不是挂在下面的副作用上：
        // 列表变化、副作用重新执行时，保留下来的项不能被一起释放
        let owner = Scope::new();
        let tree = Rc::downgrade(tree);
        let mut current: Vec<(Key, NodeId, Scope)> = Vec::new();

        // 开发工具：这个副作用维护的是哪个元素下面的哪一组
        #[cfg(feature = "inspect")]
        reactive::inspect::label_next(crate::tree::inspect_id(parent), what);
        Effect::new(move || {
            // 只订阅列表本身；下面构建视图时读到的信号不订阅
            let items = items();
            let Some(tree) = tree.upgrade() else { return };
            untracked(|| {
                let mut old: HashMap<Key, (NodeId, Scope)> = HashMap::with_capacity(current.len());
                let mut removed = Vec::new();
                for (k, node, scope) in current.drain(..) {
                    // 上一轮有重复 key 时，多出来的那项也要清掉
                    if let Some(duplicate) = old.insert(k, (node, scope)) {
                        removed.push(duplicate);
                    }
                }

                let mut next = Vec::with_capacity(items.len());
                for item in items {
                    let k = key(&item);
                    let (node, scope) = old.remove(&k).unwrap_or_else(|| {
                        let scope = owner.run(Scope::new);
                        let node = scope.run(|| tree::mount_in(&tree, parent, origin.element(view(item))));
                        (node, scope)
                    });
                    next.push((k, node, scope));
                }

                // 不再出现的项：释放作用域（绑定和项内的信号）；有退场动画的先退场，否则直接卸载
                removed.extend(old.into_values());
                for (node, scope) in removed {
                    // 拿着拖动、手势的元素在要移走的项里：趁处理器还在先发 `Cancel`
                    tree::cancel_gestures_within(&tree, node);
                    scope.dispose();
                    let mut t = tree.borrow_mut();
                    if t.has_exit(node) {
                        t.begin_exit(node);
                    } else {
                        t.unmount(node);
                    }
                }
                tree.borrow_mut().set_dynamic(parent, slot, next.iter().map(|(_, node, _)| *node).collect());
                current = next;
            });
        });
    }
}

/// 按 key 显示一份内容：key 变了先让旧的退场，退场完再挂新的
pub(crate) struct Keyed<K, V> {
    pub key: K,
    pub view: V,
    /// 调用 `child_keyed` 的地方
    pub origin: Origin,
}

impl<Key, K, V, R> Dynamic for Keyed<K, V>
where
    Key: PartialEq + Clone + 'static,
    K: Fn() -> Key + 'static,
    V: Fn(Key) -> R + 'static,
    R: View,
{
    fn mount(self: Box<Self>, tree: &TreeRef, parent: NodeId, slot: usize) {
        let Keyed { key, view, origin } = *self;
        #[cfg(feature = "inspect")]
        if let Some(location) = origin.location() {
            tree.borrow_mut().note_group(parent, slot, "child_keyed", location);
        }
        let owner = Scope::new();
        let tree = Rc::downgrade(tree);
        // 显示着的：key、节点、作用域
        let mut shown: Option<(Key, NodeId, Scope)> = None;
        // 还在退场的旧内容；它卸载以后元素树把 `exits` 加一，下面的副作用重新执行、挂上此刻的 key 的内容
        let mut exiting: Option<NodeId> = None;
        let exits = signal(0u64);

        #[cfg(feature = "inspect")]
        reactive::inspect::label_next(crate::tree::inspect_id(parent), "child_keyed");
        Effect::new(move || {
            let k = key();
            exits.get();
            let Some(tree) = tree.upgrade() else { return };
            untracked(|| {
                if let Some(old) = exiting {
                    if tree.borrow().is_mounted(old) {
                        return;
                    }
                    exiting = None;
                }
                if shown.as_ref().is_some_and(|(current, ..)| *current == k) {
                    return;
                }
                if let Some((_, node, scope)) = shown.take() {
                    tree::cancel_gestures_within(&tree, node);
                    scope.dispose();
                    let mut t = tree.borrow_mut();
                    if t.has_exit(node) {
                        t.begin_exit(node);
                        t.wait_for_exit(node, exits);
                        t.set_dynamic(parent, slot, Vec::new());
                        exiting = Some(node);
                        return;
                    }
                    t.unmount(node);
                }
                let scope = owner.run(Scope::new);
                let node = scope.run(|| tree::mount_in(&tree, parent, origin.element(view(k.clone()))));
                tree.borrow_mut().set_dynamic(parent, slot, vec![node]);
                shown = Some((k, node, scope));
            });
        });
    }
}
