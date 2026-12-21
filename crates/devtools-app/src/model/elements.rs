//! 元素树、当前选中项和属性编辑。

use super::*;

impl Model {
    // ---- 结构 ----

    /// 结构滚到这个元素，路上折着的都展开
    pub fn reveal_node(&self, node: u64) {
        let ancestors = self.ancestors_of(node);
        let defaults = self.default_collapsed();
        self.toggled.update(|t| {
            let t = Rc::make_mut(t);
            for key in ancestors {
                let collapsed = defaults.contains(&key) != t.contains(&key);
                if collapsed && !t.remove(&key) {
                    t.insert(key);
                }
            }
        });
        // 折在"还有几行"里的：这一组全部显示
        let group = self.group_of(node);
        if let Some(group) = group {
            self.expand_group(group);
        }
        self.reveal.set(Some(node));
    }

    /// 折起、展开一行
    pub fn toggle(&self, key: u64) {
        self.toggled.update(|t| {
            let t = Rc::make_mut(t);
            if !t.remove(&key) {
                t.insert(key);
            }
        });
    }

    /// 动态的一组显示全部
    pub fn expand_group(&self, group: u64) {
        if self.expanded_groups.with_untracked(|g| g.contains(&group)) {
            return;
        }
        self.expanded_groups.update(|g| {
            Rc::make_mut(g).insert(group);
        });
    }

    /// 元素树里一个元素
    pub fn node(&self, id: u64) -> Option<NodeInfo> {
        self.nodes.with(|nodes| nodes.iter().find(|n| n.id == id).cloned())
    }

    /// 元素显示的名字：`button “添加”`、`row #toolbar`
    pub fn element_label(&self, id: u64) -> String {
        self.node(id).map_or_else(|| "（已经不在了）".to_owned(), |n| node_label(&n))
    }

    /// 每一行的 key（元素是编号，动态的一组另算）和它的父行
    pub(super) fn keyed(nodes: &[NodeInfo]) -> Vec<(u64, Option<usize>)> {
        let mut out = Vec::with_capacity(nodes.len());
        let mut stack: Vec<usize> = Vec::new();
        let mut ordinal: HashMap<u64, u64> = HashMap::new();
        for (i, node) in nodes.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if nodes[top].depth >= node.depth {
                    stack.pop();
                } else {
                    break;
                }
            }
            let parent = stack.last().copied();
            let key = if node.id != 0 {
                node.id
            } else {
                // 同一个父元素下的第几组
                let parent_key = parent.map_or(0, |p| out.get(p).map_or(0, |(k, _): &(u64, Option<usize>)| *k));
                let n = ordinal.entry(parent_key).or_insert(0);
                *n += 1;
                GROUP_KEY | (parent_key.wrapping_mul(64).wrapping_add(*n) & !(GROUP_KEY | MORE_KEY))
            };
            out.push((key, parent));
            stack.push(i);
        }
        out
    }

    /// 默认折着的行：动态的一组里每一项（有子元素的）先折着，看得清一组有几项；基础控件（按钮、复选框……）
    /// 里面是控件自己的结构，也先折着
    pub(super) fn default_collapsed(&self) -> HashSet<u64> {
        self.nodes.with_untracked(|nodes| folded_by_default(nodes, &Self::keyed(nodes)))
    }

    fn ancestors_of(&self, node: u64) -> Vec<u64> {
        self.nodes.with_untracked(|nodes| {
            let keyed = Self::keyed(nodes);
            let Some(mut index) = nodes.iter().position(|n| n.id == node) else { return Vec::new() };
            let mut out = Vec::new();
            while let Some(parent) = keyed[index].1 {
                out.push(keyed[parent].0);
                index = parent;
            }
            out
        })
    }

    /// 这个元素是不是动态的一组里的一项：是的话那一组的 key
    fn group_of(&self, node: u64) -> Option<u64> {
        self.nodes.with_untracked(|nodes| {
            let keyed = Self::keyed(nodes);
            let index = nodes.iter().position(|n| n.id == node)?;
            let mut at = index;
            while let Some(parent) = keyed[at].1 {
                if nodes[parent].group.is_some() {
                    return Some(keyed[parent].0);
                }
                at = parent;
            }
            None
        })
    }

    /// 从根到它的父元素
    pub fn path_of(&self, node: u64) -> Vec<u64> {
        self.nodes.with(|nodes| {
            let keyed = Self::keyed(nodes);
            let Some(mut index) = nodes.iter().position(|n| n.id == node) else { return Vec::new() };
            let mut out = Vec::new();
            while let Some(parent) = keyed[index].1 {
                if nodes[parent].id != 0 {
                    out.push(nodes[parent].id);
                }
                index = parent;
            }
            out.reverse();
            out
        })
    }

    /// 结构里的父元素、第一个子元素、前一个、后一个兄弟（方向键走）
    pub fn neighbor(&self, node: u64, step: Step) -> Option<u64> {
        self.nodes.with_untracked(|nodes| {
            let index = nodes.iter().position(|n| n.id == node)?;
            let depth = nodes[index].depth;
            // 动态的一组那一行不是元素：跳过它往里、往外找
            let real = |i: usize| nodes[i].id != 0;
            match step {
                Step::Parent => nodes[..index].iter().rposition(|n| n.depth < depth && n.id != 0).map(|i| nodes[i].id),
                Step::Child => nodes[index + 1..].iter().take_while(|n| n.depth > depth).find(|n| n.id != 0).map(|n| n.id),
                Step::Next | Step::Previous => {
                    let parent_depth = nodes[..index].iter().rposition(|n| n.depth < depth && n.id != 0).map(|i| nodes[i].depth);
                    let siblings: Vec<usize> = (0..nodes.len())
                        .filter(|&i| real(i) && parent_depth.is_none_or(|d| nodes[i].depth > d))
                        .filter(|&i| {
                            let parent = nodes[..i].iter().rposition(|n| n.depth < nodes[i].depth && n.id != 0);
                            let mine = nodes[..index].iter().rposition(|n| n.depth < depth && n.id != 0);
                            parent == mine
                        })
                        .collect();
                    let at = siblings.iter().position(|&i| i == index)?;
                    let next = if step == Step::Next { siblings.get(at + 1) } else { at.checked_sub(1).and_then(|p| siblings.get(p)) };
                    next.map(|&i| nodes[i].id)
                }
            }
        })
    }

    /// 结构里看得见的行：折着的子孙不显示；找的时候显示对得上的和它们的祖先
    pub fn visible_rows(&self) -> Vec<TreeRow> {
        let search = self.tree_filter.get().trim().to_lowercase();
        let toggled = self.toggled.get();
        let expanded = self.expanded_groups.get();
        self.nodes.with(|nodes| {
            let keyed = Self::keyed(nodes);
            let defaults = folded_by_default(nodes, &keyed);
            let collapsed = |key: u64| defaults.contains(&key) != toggled.contains(&key);
            if !search.is_empty() {
                let mut keep = vec![false; nodes.len()];
                for (i, node) in nodes.iter().enumerate() {
                    if matches(node, &search) {
                        let mut at = Some(i);
                        while let Some(index) = at {
                            if keep[index] {
                                break;
                            }
                            keep[index] = true;
                            at = keyed[index].1;
                        }
                    }
                }
                return nodes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| keep[*i])
                    .map(|(i, n)| TreeRow { key: keyed[i].0, depth: n.depth, node: Some(n.clone()), has_children: n.child_count > 0, collapsed: false, more: None })
                    .collect();
            }
            let mut rows = Vec::new();
            // 折着的行的深度：比它深的跳过
            let mut hidden_below: Option<u32> = None;
            // 每一组已经显示了几个；超过的折成"还有几行"
            let mut groups: Vec<(u32, u64, usize, usize)> = Vec::new();
            for (i, node) in nodes.iter().enumerate() {
                if let Some(depth) = hidden_below {
                    if node.depth > depth {
                        continue;
                    }
                    hidden_below = None;
                }
                while groups.last().is_some_and(|(depth, ..)| node.depth <= *depth) {
                    groups.pop();
                }
                // 组里的直接子项：超过预览的个数时折成一行
                if let Some((depth, group, shown, total)) = groups.last_mut()
                    && node.depth == *depth + 1
                {
                    if *shown >= GROUP_PREVIEW && !expanded.contains(group) {
                        if *shown == GROUP_PREVIEW {
                            rows.push(TreeRow { key: MORE_KEY | (*group & !GROUP_KEY), depth: node.depth, node: None, has_children: false, collapsed: false, more: Some((*total - GROUP_PREVIEW, *group)) });
                            *shown += 1;
                        }
                        // 这一项和它的子孙都不显示
                        hidden_below = Some(node.depth);
                        continue;
                    }
                    *shown += 1;
                }
                let key = keyed[i].0;
                let has_children = node.child_count > 0;
                let folded = has_children && collapsed(key);
                rows.push(TreeRow { key, depth: node.depth, node: Some(node.clone()), has_children, collapsed: folded, more: None });
                if node.group.is_some() {
                    groups.push((node.depth, key, 0, node.child_count as usize));
                }
                if folded {
                    hidden_below = Some(node.depth);
                }
            }
            rows
        })
    }

    // ---- 改元素 ----

    /// 现场改属性
    pub fn set_property(&self, node: u64, name: &str, value: &str) {
        if name == "text" && self.edited_texts.with_untracked(|e| !e.contains(&node)) {
            self.edited_texts.update(|e| e.push(node));
        }
        self.sending_value(ValueKey::new(node, None, name), value);
        self.send(&Request::SetProperty { node, name: name.to_owned(), value: value.to_owned() });
    }

    /// 现场改样式对象在一个状态（空的是平时）下给这个元素的值
    pub fn set_style_property(&self, node: u64, name: &str, state: &str, value: &str) {
        self.sending_value(ValueKey::new(node, Some(state), name), value);
        self.send(&Request::SetStyleProperty { node, name: name.to_owned(), state: state.to_owned(), value: value.to_owned() });
    }

    /// 在元素上的状态那一节里改一个值：记下它是在这里加的（列在这一节，不算改样式对象）
    pub fn set_own_state_value(&self, node: u64, name: &str, state: &str, value: &str) {
        if !self.own_state_values.with_untracked(|v| v.iter().any(|(n, s, p)| *n == node && s == state && p == name)) {
            self.own_state_values.update(|v| v.push((node, state.to_owned(), name.to_owned())));
        }
        self.set_style_property(node, name, state, value);
    }

    /// 这个状态下的值是在元素上的状态那一节里加的
    pub fn is_own_state_value(&self, node: u64, state: &str, name: &str) -> bool {
        self.own_state_values.with(|v| v.iter().any(|(n, s, p)| *n == node && s == state && p == name))
    }

    /// 还原样式对象在一个状态下改过的值
    pub fn restore_style_property(&self, node: u64, name: &str, state: &str) {
        self.drop_invalid(node, Some(state), name);
        if self.own_state_values.with_untracked(|v| v.iter().any(|(n, s, p)| *n == node && s == state && p == name)) {
            self.own_state_values.update(|v| v.retain(|(n, s, p)| !(*n == node && s == state && p == name)));
        }
        self.send(&Request::RestoreStyleProperty { node, name: name.to_owned(), state: state.to_owned() });
    }

    /// 还原现场改过的属性（`None` 是这个元素上全部的：删掉的、换了名字的、加的状态一起）
    pub fn restore_property(&self, node: u64, name: Option<&str>) {
        if name.is_none_or(|n| n == "text") && self.edited_texts.with_untracked(|e| e.contains(&node)) {
            self.edited_texts.update(|e| e.retain(|n| *n != node));
        }
        match name {
            Some(name) => self.drop_invalid(node, None, name),
            None => {
                self.renamed.update(|r| r.retain(|(n, ..)| *n != node));
                self.element_states.update(|s| s.retain(|(n, _)| *n != node));
                self.own_state_values.update(|v| v.retain(|(n, ..)| *n != node));
                self.invalid.update(|v| v.retain(|i| i.key.node != node));
            }
        }
        self.send(&Request::RestoreProperty { node, name: name.map(str::to_owned) });
    }

    /// 元素上一个值清空了：这一行不要了。代码里设的删掉（划掉，能还原），开发工具加的撤掉
    pub fn clear_property(&self, node: u64, name: &str) {
        self.drop_invalid(node, None, name);
        let in_code = self.detail.with_untracked(|d| {
            d.as_ref().filter(|d| d.id == node).and_then(|d| d.props.iter().find(|p| p.name == name)).is_some_and(|p| p.in_code && p.removed.is_none())
        });
        if in_code { self.remove_property(node, name) } else { self.restore_property(node, Some(name)) }
    }

    /// 写错了的值：元素上的 `state` 是 `None`
    pub fn invalid_value(&self, node: u64, state: Option<&str>, name: &str) -> Option<Invalid> {
        let key = ValueKey::new(node, state, name);
        self.invalid.with(|v| v.iter().find(|i| i.key == key).cloned())
    }

    /// 不管写错的那一行了：回到应用里此刻的值
    pub fn drop_invalid(&self, node: u64, state: Option<&str>, name: &str) {
        let key = ValueKey::new(node, state, name);
        if self.invalid.with_untracked(|v| v.iter().any(|i| i.key == key)) {
            self.invalid.update(|v| v.retain(|i| i.key != key));
        }
    }

    /// 要发一个值：先不算写错（改对了就没了），记下最后发的是什么
    fn sending_value(&self, key: ValueKey, value: &str) {
        self.drop_invalid(key.node, key.state.as_deref(), &key.name);
        self.sent_values.update(|sent| {
            sent.retain(|(k, _)| *k != key);
            sent.push((key, value.to_owned()));
            if sent.len() > 64 {
                sent.remove(0);
            }
        });
    }

    /// 应用说这个值没改成：是这个值最后一次发的，就当写错的留着（划掉）
    pub(super) fn value_failed(&self, edit: FailedEdit, message: String) {
        let key = ValueKey::new(edit.node, edit.state.as_deref(), &edit.name);
        let latest = self.sent_values.with(|sent| sent.iter().any(|(k, v)| *k == key && *v == edit.value));
        if !latest {
            return;
        }
        self.invalid.update(|v| {
            v.retain(|i| i.key != key);
            v.push(Invalid { key, value: edit.value, message });
        });
    }

    /// 删掉元素上的一个属性：元素回到没写它的样子（样式对象给了值的用样式对象的，不然继承或者默认值）
    pub fn remove_property(&self, node: u64, name: &str) {
        self.send(&Request::RemoveProperty { node, name: name.to_owned() });
    }

    /// 元素上的属性换个名字，`to` 是空的时是删掉：代码里设的删掉、开发工具加的撤掉，新名字接过它此刻的值。
    /// 换过一次再换，"从哪个改来"还是最早的那个
    pub fn rename_property(&self, node: u64, from: &str, to: &str) {
        if from == to {
            return;
        }
        let Some(prop) = self.detail.with_untracked(|d| d.as_ref().filter(|d| d.id == node).and_then(|d| d.props.iter().find(|p| p.name == from).cloned())) else { return };
        let earlier = self.renamed.with_untracked(|r| r.iter().find(|(n, _, t)| *n == node && t == from).map(|(_, f, _)| f.clone()));
        if earlier.is_some() || !prop.in_code {
            self.restore_property(node, Some(from));
        } else {
            self.remove_property(node, from);
        }
        self.renamed.update(|r| r.retain(|(n, _, t)| !(*n == node && t == from)));
        if to.is_empty() {
            return;
        }
        self.set_property(node, to, &prop.value);
        if let Some(original) = earlier.or_else(|| prop.in_code.then(|| from.to_owned())) {
            self.renamed.update(|r| r.push((node, original, to.to_owned())));
        }
    }

    /// 撤掉换名字：新的撤掉，原来的回来
    pub fn undo_rename(&self, node: u64, to: &str) {
        let Some(from) = self.renamed.with_untracked(|r| r.iter().find(|(n, _, t)| *n == node && t == to).map(|(_, f, _)| f.clone())) else { return };
        self.renamed.update(|r| r.retain(|(n, _, t)| !(*n == node && t == to)));
        self.restore_property(node, Some(to));
        self.restore_property(node, Some(&from));
    }

    /// 删掉的属性回来（它换了名字的，新的那个一起撤掉）
    pub fn restore_removed(&self, node: u64, name: &str) {
        let renamed_to = self.renamed.with_untracked(|r| r.iter().find(|(n, f, _)| *n == node && f == name).map(|(_, _, t)| t.clone()));
        match renamed_to {
            Some(to) => self.undo_rename(node, &to),
            None => self.restore_property(node, Some(name)),
        }
    }

    /// 元素上加一个状态（还没有值，先列出来写）
    pub fn add_element_state(&self, node: u64, state: &str) {
        if self.element_states.with_untracked(|s| !s.iter().any(|(n, st)| *n == node && st == state)) {
            self.element_states.update(|s| s.push((node, state.to_owned())));
        }
    }

    /// 去掉元素上加的一个状态：这个状态下在这一节里加的值都撤掉（样式对象那一块里改的不动）
    pub fn remove_element_state(&self, node: u64, state: &str) {
        let names: Vec<String> = untracked(|| self.section_values(node, state));
        for name in names {
            self.restore_style_property(node, &name, state);
        }
        self.element_states.update(|s| s.retain(|(n, st)| !(*n == node && st == state)));
    }

    /// 元素上的状态那一节列哪些值：这个状态下开发工具设的值里，样式对象在这个状态下没写的，和在这一节里加的
    pub fn section_values(&self, node: u64, state: &str) -> Vec<String> {
        self.detail.with(|d| {
            let Some(d) = d.as_ref().filter(|d| d.id == node) else { return Vec::new() };
            let declared = |name: &str| d.styles.iter().any(|s| s.declarations.iter().any(|x| x.state == state && x.name == name));
            d.state_edits.iter().filter(|e| e.state == state && (!declared(&e.name) || self.is_own_state_value(node, state, &e.name))).map(|e| e.name.clone()).collect()
        })
    }

    /// 切换一个强制的状态
    pub fn toggle_state(&self, name: &str) {
        let Some(detail) = self.detail.get_untracked() else { return };
        let mut states: Vec<String> = detail.states.iter().filter(|s| s.forced).map(|s| s.name.clone()).collect();
        match states.iter().position(|s| s == name) {
            Some(index) => {
                states.remove(index);
            }
            None => states.push(name.to_owned()),
        }
        self.send(&Request::ForceStates { node: detail.id, states });
    }
}
