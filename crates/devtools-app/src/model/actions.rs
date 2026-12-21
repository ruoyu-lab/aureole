//! 信号观察、编辑器联动和命令面板。

use super::*;

impl Model {
    // ---- 信号 ----

    /// 显示、不显示框架内部的
    pub fn set_internals(&self, on: bool) {
        self.internals.set(on);
        self.send(&Request::SignalFilter { internals: on });
    }

    /// 按文字改信号的值
    pub fn set_signal(&self, id: u64, value: &str) {
        self.send(&Request::SetSignal { id, value: value.to_owned() });
    }

    /// 信号的名字：读源码那一行（`let draft = signal(..)` 里的 `draft`）；读不到时是 `None`
    pub fn signal_name(&self, location: Option<&SourceLocation>) -> Option<String> {
        let cwd = self.connected.with(|c| c.as_ref().map(|c| c.cwd.clone()))?;
        source::name_at(&cwd, location?)
    }

    /// 信号显示的名字：读到的名字，读不到时是类型
    pub fn signal_title(&self, info: &SignalInfo) -> String {
        self.signal_name(info.location.as_ref()).unwrap_or_else(|| short_type(info.type_name.as_deref().unwrap_or("副作用")))
    }

    /// 同步信号行级槽位：仅在单条信号变化时更新对应槽位，移除已消失信号并释放其槽位信号
    pub(super) fn sync_signal_slots(&self, nodes: &[SignalInfo]) {
        let live: HashSet<u64> = nodes.iter().map(|n| n.id).collect();
        self.signal_slots.update(|slots| {
            slots.retain(|id, slot| {
                let keep = live.contains(id);
                if !keep {
                    slot.info.dispose();
                    slot.write_pulse.dispose();
                }
                keep
            });
            for info in nodes {
                match slots.get(&info.id) {
                    Some(slot) => {
                        if slot.info.with_untracked(|cur| cur != info) {
                            slot.info.set(info.clone());
                        }
                    }
                    None => {
                        slots.insert(info.id, SignalSlot { info: signal(info.clone()), write_pulse: signal(0) });
                    }
                }
            }
        });
    }

    pub(super) fn clear_signal_slots(&self) {
        self.signal_slots.update(|slots| {
            for (_, slot) in slots.drain() {
                slot.info.dispose();
                slot.write_pulse.dispose();
            }
        });
    }

    /// 取单个信号的行级细粒度槽位
    pub fn signal_slot(&self, id: u64) -> Option<SignalSlot> {
        self.signal_slots.with(|slots| slots.get(&id).copied())
    }

    /// 一个信号的概况（列表里的）
    pub fn signal(&self, id: u64) -> Option<SignalInfo> {
        self.signals.with(|all| all.iter().find(|s| s.id == id).cloned()).or_else(|| self.signal_detail.with(|d| d.as_ref().filter(|d| d.info.id == id).map(|d| d.info.clone())))
    }

    /// 筛过的信号，按创建的文件分组：(文件, 信号)
    pub fn signal_groups(&self) -> Vec<(String, Vec<SignalInfo>)> {
        let search = self.signal_filter.get().trim().to_lowercase();
        let kind = self.signal_kind.get();
        self.signals.with(|all| {
            let mut groups: Vec<(String, Vec<SignalInfo>)> = Vec::new();
            for signal in all.iter().filter(|s| kind.is_none_or(|k| s.kind == k)) {
                let file = signal.location.as_ref().map_or_else(|| "（不知道在哪）".to_owned(), |l| short_file(&l.file));
                if !search.is_empty() {
                    let name = self.signal_name(signal.location.as_ref()).unwrap_or_default();
                    let at = signal.location.as_ref().map(SourceLocation::short).unwrap_or_default();
                    let hay = format!("{name} {at} {} {}", signal.type_name.as_deref().unwrap_or_default(), signal.value.as_deref().unwrap_or_default()).to_lowercase();
                    if !hay.contains(&search) {
                        continue;
                    }
                }
                match groups.iter_mut().find(|(f, _)| *f == file) {
                    Some((_, list)) => list.push(signal.clone()),
                    None => groups.push((file, vec![signal.clone()])),
                }
            }
            // 应用自己的在前面，框架的在后面
            groups.sort_by_key(|(file, list)| (list.first().and_then(|s| s.location.as_ref()).is_some_and(|l| l.framework), file.clone()));
            groups
        })
    }

    // ---- 在编辑器里打开、复制 ----

    /// 在编辑器里打开源码的这一行
    pub fn open_source(&self, location: &SourceLocation) {
        let cwd = self.connected.with_untracked(|c| c.as_ref().map(|c| c.cwd.clone())).unwrap_or_default();
        let message = match source::open(&cwd, location) {
            Ok(()) => format!("在编辑器里打开了 {}", location.short()),
            Err(error) => error,
        };
        self.notice.set(Some(message));
    }

    /// 选中的元素设过的属性写成链式方法，复制
    pub fn copy_element_code(&self) {
        let Selection::Element(id) = self.selection.get_untracked() else { return };
        let Some(detail) = self.detail.get_untracked().filter(|d| d.id == id) else { return };
        let node = untracked(|| self.node(id));
        let kind = node.as_ref().map_or_else(|| detail.kind.clone(), display_kind);
        let summary = node.and_then(|n| n.summary);
        self.copy(crate::code::element_code(&detail, &kind, summary.as_deref()), "复制了这个元素的链式写法");
    }

    /// 复制到剪贴板，告诉用户
    pub fn copy(&self, text: String, done: &str) {
        aureole::clipboard::write_text(text);
        self.notice.set(Some(done.to_owned()));
    }

    // ---- ⌘K ----

    /// 打开、关上 ⌘K
    pub fn set_palette(&self, open: bool) {
        batch(|| {
            self.palette.set(open);
            self.palette_query.set(String::new());
            self.palette_index.set(0);
        });
    }

    /// ⌘K 里对得上的：元素、信号、命令
    pub fn palette_items(&self) -> Vec<PaletteItem> {
        let query = self.palette_query.get().trim().to_lowercase();
        let paused = self.frozen.get().is_some();
        let mut items: Vec<PaletteItem> = Vec::new();
        self.nodes.with(|nodes| {
            for n in nodes.iter().filter(|n| n.id != 0) {
                items.push(PaletteItem {
                    kind: "元素",
                    title: node_label(n),
                    note: n.location.as_ref().map(SourceLocation::short).unwrap_or_default(),
                    action: PaletteAction::Element(n.id),
                });
            }
        });
        self.signals.with(|signals| {
            for s in signals.iter() {
                let name = self.signal_title(s);
                let ty = s.type_name.as_deref().map(short_type).unwrap_or_default();
                items.push(PaletteItem {
                    kind: "信号",
                    title: if ty.is_empty() || ty == name { name } else { format!("{name}  {ty}") },
                    note: s.location.as_ref().map(SourceLocation::short).unwrap_or_default(),
                    action: PaletteAction::Signal(s.id),
                });
            }
        });
        let commands = [
            ("在应用里选取", "⇧⌘C", PaletteAction::Pick),
            (if paused { "继续应用的动画" } else { "暂停应用的动画" }, "空格", PaletteAction::TogglePause),
            ("慢放 0.25×", "", PaletteAction::Speed(25)),
            ("正常速度", "", PaletteAction::Speed(100)),
            (if self.outlines.get() { "收起轮廓" } else { "在应用里画出所有元素的轮廓" }, "", PaletteAction::Outlines),
            (if self.repaints.get() { "重画的地方不再闪" } else { "在应用里重画的地方闪一下" }, "", PaletteAction::Repaints),
            (if self.layers.get() { "收起合成层" } else { "在应用里画出合成层" }, "", PaletteAction::Layers),
        ];
        items.extend(commands.into_iter().map(|(title, note, action)| PaletteItem { kind: "命令", title: title.to_owned(), note: note.to_owned(), action }));
        if matches!(self.selection.get(), Selection::Element(_)) {
            items.push(PaletteItem { kind: "命令", title: "复制选中的元素的代码".to_owned(), note: String::new(), action: PaletteAction::CopyCode });
        }
        if query.is_empty() {
            // 没输入时命令在前面
            items.sort_by_key(|i| i.kind != "命令");
            return items;
        }
        items.retain(|i| format!("{} {} {}", i.kind, i.title, i.note).to_lowercase().contains(&query));
        items
    }

    /// 选了 ⌘K 里的一项
    pub fn run_palette(&self, action: PaletteAction) {
        self.set_palette(false);
        match action {
            PaletteAction::Element(id) => self.select_element(id),
            PaletteAction::Signal(id) => self.select(Selection::Signal(id)),
            PaletteAction::Pick => self.set_picking(true),
            PaletteAction::TogglePause => self.toggle_pause(),
            PaletteAction::Speed(percent) => self.set_speed(f64::from(percent) / 100.0),
            PaletteAction::Outlines => self.outlines.update(|o| *o = !*o),
            PaletteAction::Repaints => self.repaints.update(|o| *o = !*o),
            PaletteAction::Layers => self.layers.update(|o| *o = !*o),
            PaletteAction::CopyCode => self.copy_element_code(),
        }
    }
}
