//! 标签页：一排标签，选中那个下面一条强调色，换标签时滑过去。只是标签条，下面的内容按选中的值自己换。

use std::sync::atomic::{AtomicU64, Ordering};

use aureole::prelude::*;

use crate::parts::tabs as part;

/// 标签条，[`tabs`] 建
pub struct Tabs<K: Clone + PartialEq + 'static> {
    selected: Signal<K>,
    tabs: Vec<(K, String)>,
}

/// 选中的标签绑定到 `selected`
pub fn tabs<K: Clone + PartialEq + 'static>(selected: Signal<K>) -> Tabs<K> {
    Tabs { selected, tabs: Vec::new() }
}

impl<K: Clone + PartialEq + 'static> Tabs<K> {
    /// 一个标签：选中它时 `selected` 是 `key`
    pub fn tab(mut self, key: K, label: impl Into<String>) -> Self {
        self.tabs.push((key, label.into()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        // 下面那条是一个共享元素：从旧的标签上卸掉、在新的标签上挂上，中间飞过去
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ink = format!("aureole-kit.tabs.{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let Tabs { selected, tabs } = self;
        let keys: Vec<K> = tabs.iter().map(|(k, _)| k.clone()).collect();
        let mut bar = row().style(&part::ROOT.style());
        for (key, label) in tabs {
            let this = key.clone();
            let on = move || selected.get() == this;
            let states = States::new().selected(on.clone());
            let ink = ink.clone();
            let pick = key.clone();
            bar = bar.child(
                column()
                    .style_with(&part::TAB.style(), &states)
                    .name(format!("tab:{label}"))
                    .focusable(true)
                    .accessibility_role(Role::Tab)
                    .accessibility_name(label.clone())
                    .on_click(move || selected.set(pick.clone()))
                    .child(column().grow(1).justify(Justify::Center).child(text(label)))
                    .child_when(on.clone(), move || rect().style(&part::INK.style()).width(pct(100)).shared_with(ink.clone(), crate::motion::slide()))
                    .child_when(move || !on(), || rect().height(2)),
            );
        }
        // ← → 换标签
        let bar = bar.on_key_down(move |e: &KeyEvent| {
            let step = if e.is("ArrowRight") {
                1
            } else if e.is("ArrowLeft") {
                -1
            } else {
                return;
            };
            let at = keys.iter().position(|k| *k == selected.get_untracked()).unwrap_or(0) as isize;
            if let Some(next) = keys.get((at + step).rem_euclid(keys.len().max(1) as isize) as usize) {
                selected.set(next.clone());
                e.stop_propagation();
            }
        });
        column().accessibility_role(Role::TabList).child(bar).child(rect().style(&part::LINE.style()))
    }
}

impl<K: Clone + PartialEq + 'static> View for Tabs<K> {
    fn into_element(self) -> Element {
        self.build()
    }
}
