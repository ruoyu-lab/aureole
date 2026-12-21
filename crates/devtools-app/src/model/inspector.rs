//! 指认、控制台、性能采样和过渡预览。

use super::*;

impl Model {
    // ---- 指认 ----

    /// 选中一个：元素、事件、帧、动画、信号
    pub fn select(&self, selection: Selection) {
        let before = self.selection.get_untracked();
        // 选中的不在这一页看：换到它那一页（这一页选中的记下，切回来时接着看）
        if let Some(page) = Left::of(selection)
            && page != self.left.get_untracked()
        {
            self.remember_page_selection();
            self.left.set(page);
            if page == Left::Console {
                self.console_unseen.set(0);
            }
        }
        batch(|| {
            self.selection.set(selection);
            self.editing.set(None);
            self.signal_editing.set(false);
            if !matches!(selection, Selection::Element(_)) {
                self.computed_filter.set(String::new());
            }
        });
        let element = |s: Selection| if let Selection::Element(id) = s { Some(id) } else { None };
        let animation = |s: Selection| if let Selection::Animation(seq) = s { Some(seq) } else { None };
        let signal = |s: Selection| if let Selection::Signal(id) = s { Some(id) } else { None };
        if let Selection::Write(seq) = selection
            && selection != before
        {
            self.write_effects.set(None);
            self.send(&Request::WriteEffects { seq });
        }
        if element(selection) != element(before) {
            self.history.update(|s| s.draft = None);
            self.why_open.set(None);
        }
        if element(selection) != element(before) || element(selection).is_some() {
            if element(selection) != element(before) {
                self.detail.set(None);
            }
            let layout_start = (self.element_tab.get_untracked() == ElementTab::Layout && element(selection).is_some()).then_some(0);
            self.send(&Request::Select { node: element(selection), layout_start });
        }
        if animation(selection) != animation(before) {
            self.curve.set(None);
            self.send(&Request::SelectAnimation { seq: animation(selection) });
        }
        if signal(selection) != signal(before) {
            self.signal_detail.set(None);
            self.signal_detail_at.set(None);
            self.send(&Request::SelectSignal { id: signal(selection) });
        }
    }

    // ---- 控制台 ----

    pub(super) fn add_console(&self, entries: Vec<ConsoleEntry>, watches: Vec<WatchInfo>, dropped: u64) {
        if !entries.is_empty() {
            let errors = entries.iter().filter(|e| e.level == ConsoleLevel::Error).count() as u32;
            if errors > 0 && self.left.get_untracked() != Left::Console {
                self.console_unseen.update(|n| *n += errors);
            }
            self.console.update(|all| {
                let all = Rc::make_mut(all);
                let known = all.back().map_or(0, |e| e.seq);
                all.extend(entries.into_iter().filter(|e| e.seq > known).map(Rc::new));
                while all.len() > MAX_CONSOLE {
                    all.pop_front();
                }
            });
        }
        if !watches.is_empty() {
            self.watches.update(|all| {
                let all = Rc::make_mut(all);
                for w in watches {
                    match all.iter_mut().find(|x| x.info.id == w.id) {
                        Some(x) => {
                            if x.info.value != w.value {
                                x.history.push((w.time, w.value.clone()));
                                if x.history.len() > MAX_WATCH_HISTORY {
                                    x.history.remove(0);
                                }
                            }
                            x.info = w;
                        }
                        None => {
                            if all.len() >= MAX_WATCHES {
                                all.remove(0);
                            }
                            all.push(Watch { history: vec![(w.time, w.value.clone())], info: w });
                        }
                    }
                }
            });
        }
        if self.console_dropped.get_untracked() != dropped {
            self.console_dropped.set(dropped);
        }
    }

    /// 清空控制台：只清工具里的，应用、终端里的不动；之后打的接着来
    pub fn clear_console(&self) {
        batch(|| {
            self.console.set(Rc::default());
            self.console_open.set(Rc::default());
            self.console_unseen.set(0);
            if matches!(self.selection.get_untracked(), Selection::Console(_)) {
                self.selection.set(Selection::None);
            }
        });
    }

    /// 点一行前面的 ▶：展开、收起它下面的详情
    pub fn toggle_console_detail(&self, seq: u64) {
        self.toggle_console_open(&format!("d{seq}"));
    }

    /// 时间线上点了一条：展开它的详情、滚过去
    pub fn reveal_console(&self, seq: u64) {
        let key = format!("d{seq}");
        if !self.console_open.with_untracked(|o| o.contains(&key)) {
            self.toggle_console_open(&key);
        }
        self.console_reveal.set(Some(seq));
        self.select(Selection::Console(seq));
    }

    /// 展开、收起控制台里的一个值
    pub fn toggle_console_open(&self, key: &str) {
        self.console_open.update(|open| {
            let open = Rc::make_mut(open);
            if !open.remove(key) {
                open.insert(key.to_owned());
            }
        });
    }

    /// 控制台里的一条（编号）
    pub fn console_entry(&self, seq: u64) -> Option<Rc<ConsoleEntry>> {
        self.console.with(|all| {
            let i = all.partition_point(|e| e.seq < seq);
            all.get(i).filter(|e| e.seq == seq).cloned()
        })
    }

    /// 换一页（标题栏的页签）：这一页选中的记下，那一页上次选中的接着看
    pub fn show_page(&self, page: Left) {
        if page == self.left.get_untracked() {
            return;
        }
        self.remember_page_selection();
        let back = self.page_selections.with(|s| s[page as usize]);
        self.left.set(page);
        if page == Left::Console {
            self.console_unseen.set(0);
        }
        self.select(back);
    }

    fn remember_page_selection(&self) {
        let (page, now) = (self.left.get_untracked(), self.selection.get_untracked());
        self.page_selections.update(|s| s[page as usize] = now);
    }

    /// 这一页左栏的宽（控制台、性能没有检查器，用不到）
    pub fn page_left_width(&self) -> Signal<f32> {
        match self.left.get() {
            Left::Signals => self.signals_left_width,
            Left::Tree | Left::Console | Left::Performance => self.left_width,
        }
    }

    // ---- 性能 ----

    /// 应用发来一次读数：太老的不要
    pub(super) fn add_perf(&self, sample: PerfSample) {
        let newest = sample.time;
        self.perf.update(|all| {
            let all = Rc::make_mut(all);
            all.push_back(sample);
            while all.front().is_some_and(|s| s.time < newest - PERF_KEEP) {
                all.pop_front();
            }
        });
    }

    /// 换成这一套模拟，告诉应用
    pub fn set_simulation(&self, simulation: Simulation) {
        if self.simulation.get_untracked() != simulation {
            self.simulation.set(simulation);
            self.send(&Request::Simulate { simulation });
        }
    }

    /// 暂停、接着看性能的曲线（读数照收）
    pub fn toggle_perf_pause(&self) {
        let latest = self.perf.with_untracked(|all| all.back().map(|s| s.time));
        self.perf_frozen.set(if self.perf_frozen.get_untracked().is_some() { None } else { latest });
    }

    /// 仅当布局页可见时订阅所选节点的子项几何。
    pub fn show_element_tab(&self, tab: ElementTab) {
        let previous = self.element_tab.get_untracked();
        if previous == tab { return; }
        self.element_tab.set(tab);
        if (tab == ElementTab::Layout || previous == ElementTab::Layout)
            && let Selection::Element(id) = self.selection.get_untracked()
        {
            self.point_at(None);
            self.send(&Request::Select { node: Some(id), layout_start: (tab == ElementTab::Layout).then_some(0) });
        }
    }

    /// 切换到直接子项中的某一页，应用端按实际剩余数量修正起点。
    pub fn layout_page(&self, id: u64, start: usize) {
        if self.selection.get_untracked() == Selection::Element(id) && self.element_tab.get_untracked() == ElementTab::Layout {
            self.point_at(None);
            self.send(&Request::Select { node: Some(id), layout_start: Some(start) });
        }
    }

    /// 选中一个元素，结构里滚到它
    pub fn select_element(&self, id: u64) {
        batch(|| {
            self.reveal_node(id);
            self.select(Selection::Element(id));
        });
    }

    /// 选中的那个所在的元素：选中的元素、事件的目标、动画所在的元素
    pub fn selected_element(&self) -> Option<u64> {
        match self.selection.get() {
            Selection::Element(id) => Some(id),
            Selection::Event(seq) => self.events.with(|all| all.iter().find(|e| e.seq == seq).and_then(|e| e.path.first().map(|p| p.id))),
            Selection::Animation(seq) => self.animations.with(|all| all.iter().find(|a| a.seq == seq).map(|a| a.node)),
            _ => None,
        }
    }

    /// 应用的窗口里该画什么：只在鼠标指着左栏结构里的一行时框出那个元素（别的时候不画，免得挡住在调的样子）；
    /// 另外是自己打开的轮廓、重画的地方闪一下、合成层。选取时应用自己画指针下的元素
    pub fn highlight_wanted(&self) -> Highlight {
        if self.connected.with(Option::is_none) {
            return Highlight::default();
        }
        Highlight {
            hover: self.hover.get(),
            outlines: self.outlines.get(),
            layout: self.layout_hint(),
            repaints: self.repaints.get(),
            layers: self.layers.get(),
            ..Highlight::default()
        }
    }

    /// 指着选中的元素的一个布局属性：画哪一块、标签上写什么（`.padding(5 6)`）
    fn layout_hint(&self) -> Option<LayoutHint> {
        let name = self.layout_hover.with(|v| v.last().cloned())?;
        let Selection::Element(node) = self.selection.get() else { return None };
        let (part, sides) = layout_part(&name)?;
        let value = self.detail.with(|d| d.as_ref().filter(|d| d.id == node).and_then(|d| d.props.iter().find(|p| p.name == name)).map(|p| p.value.clone()));
        let label = match value {
            _ if name == "content" => "内容".to_owned(),
            Some(value) => format!(".{name}({value})"),
            None => format!(".{name}"),
        };
        Some(LayoutHint { node, part, sides, label })
    }

    /// 指着（`inside`）、离开一个布局属性的一行
    pub fn point_layout(&self, name: &str, inside: bool) {
        self.layout_hover.update(|v| {
            v.retain(|n| n != name);
            if inside {
                v.push(name.to_owned());
            }
        });
    }

    // ---- 过渡 ----

    /// 换掉（或者加上）一条过渡的曲线：应用里马上用上
    pub fn set_transition(&self, node: u64, name: &str, curve: CurveInfo) {
        self.send(&Request::SetTransition { node, name: name.to_owned(), curve });
    }

    /// 撤掉对一条过渡的改动：换回原来的曲线，加的撤掉
    pub fn restore_transition(&self, node: u64, name: &str) {
        if self.curve_editing.with_untracked(|e| e.as_ref().is_some_and(|(n, p)| *n == node && p == name)) {
            self.curve_editing.set(None);
        }
        self.send(&Request::RestoreTransition { node, name: name.to_owned() });
    }

    /// 在应用里放一遍一条过渡
    pub fn play_transition(&self, node: u64, name: &str) {
        self.send(&Request::PlayTransition { node, name: name.to_owned() });
    }

    /// 指着一个元素（离开时传 `None`）
    pub fn point_at(&self, node: Option<u64>) {
        if self.hover.get_untracked() != node {
            self.hover.set(node);
        }
    }

    /// 开始、结束在应用里选取
    pub fn set_picking(&self, on: bool) {
        if self.connected.with_untracked(Option::is_none) {
            return;
        }
        self.picking.set(on);
        self.send(&Request::Pick { on });
    }
}
