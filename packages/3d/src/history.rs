//! 场景撤销/重做历史记录（[`HistoryOptions`]）与可编辑网格场景集成（`Scene3D::edit_mesh`）。
//!
//! 按职责拆分为：
//! - `history.rs`：配置选项、历史栈管理、事务与连续合并控制、[`Scene3D`] 公开历史与网格编辑接口；
//! - `history/ops.rs`：可逆场景操作枚举（`SceneOp`）、内存字节估算、重放与连续合并压缩；
//! - `history/tests.rs`：400 步随机修改全字段快照撤销/重做往返测试。

mod ops;

use std::collections::VecDeque;
use std::sync::Arc;

use crate::scene::Change;
use crate::editing::{EditAction, EditError, EditMesh, EditSource, EvaluatedMesh, NormalMode};
use crate::scene::{MeshId, MeshRecord, Scene3D};

pub(crate) use ops::{SceneOp, TransformDelta};
use ops::{Rebuild, Rebuilt, coalesce_or_push};

/// 大网格阈值：超过该估算字节数时，历史记录只保留 `EditMesh` 快照而在撤销/重做时按需重生成 `MeshData`
const LARGE_EDIT_MESH_BYTES: usize = 256 * 1024;

/// 场景历史记录（撤销/重做）的配置选项
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryOptions {
    /// 历史栈允许占用的最大内存（字节，默认 64 MiB）；超出后自动丢弃最早的步骤
    pub max_bytes: usize,
    /// 最多保留的撤销步数（`0` 表示仅按 `max_bytes` 限制，默认 `0`）
    pub max_steps: usize,
}

impl Default for HistoryOptions {
    fn default() -> Self {
        Self { max_bytes: 64 * 1024 * 1024, max_steps: 0 }
    }
}

impl HistoryOptions {
    /// 构造默认历史记录配置（64 MiB 内存上限）
    pub fn new() -> Self {
        Self::default()
    }

    /// 链式设置内存上限（字节）
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// 链式设置最大步数上限（`0` 表示不单独限制步数）
    pub fn with_max_steps(mut self, max_steps: usize) -> Self {
        self.max_steps = max_steps;
        self
    }
}

struct HistoryEntry {
    name: String,
    ops: Vec<SceneOp>,
    bytes: usize,
}

impl HistoryEntry {
    fn new(name: String, ops: Vec<SceneOp>) -> Self {
        let bytes = std::mem::size_of::<Self>() + name.len() + ops.iter().map(SceneOp::estimated_bytes).sum::<usize>();
        Self { name, ops, bytes }
    }
}

struct OpenGroup {
    name: String,
    ops: Vec<SceneOp>,
}

/// 挂在 `SceneInner` 内部的历史栈状态（仅在启用历史后按需分配）
pub(crate) struct HistoryState {
    options: HistoryOptions,
    undo_stack: VecDeque<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    total_bytes: usize,
    tx_depth: u32,
    active_tx: Option<OpenGroup>,
    active_merge: Option<OpenGroup>,
}

impl HistoryState {
    fn new(options: HistoryOptions) -> Self {
        Self {
            options,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            total_bytes: 0,
            tx_depth: 0,
            active_tx: None,
            active_merge: None,
        }
    }

    pub(crate) fn push(&mut self, default_name: &'static str, op: SceneOp) {
        if self.tx_depth > 0
            && let Some(tx) = self.active_tx.as_mut()
        {
            coalesce_or_push(&mut tx.ops, op);
            return;
        }
        if let Some(merge) = self.active_merge.as_mut() {
            coalesce_or_push(&mut merge.ops, op);
            return;
        }
        self.commit_entry(default_name.to_owned(), vec![op]);
    }

    fn begin_tx(&mut self, name: String) {
        self.tx_depth += 1;
        if self.tx_depth == 1 {
            self.active_tx = Some(OpenGroup { name, ops: Vec::new() });
        }
    }

    fn end_tx(&mut self) {
        if self.tx_depth == 0 {
            return;
        }
        self.tx_depth -= 1;
        if self.tx_depth == 0
            && let Some(tx) = self.active_tx.take()
            && !tx.ops.is_empty()
        {
            if let Some(merge) = self.active_merge.as_mut() {
                for op in tx.ops {
                    coalesce_or_push(&mut merge.ops, op);
                }
            } else {
                self.commit_entry(tx.name, tx.ops);
            }
        }
    }

    fn begin_merge(&mut self, name: String) {
        self.end_merge();
        self.active_merge = Some(OpenGroup { name, ops: Vec::new() });
    }

    fn end_merge(&mut self) {
        if let Some(mut merge) = self.active_merge.take()
            && !merge.ops.is_empty()
        {
            // 拖动中暂存起始曲面便于立即取消，提交时只保留控制数据。
            for op in &mut merge.ops {
                if let SceneOp::ReplaceMesh { before_edit: Some(edit), before_data, .. } = op
                    && edit.subdivision.is_some()
                {
                    *before_data = None;
                }
            }
            if self.tx_depth > 0
                && let Some(tx) = self.active_tx.as_mut()
            {
                for op in merge.ops {
                    coalesce_or_push(&mut tx.ops, op);
                }
            } else {
                self.commit_entry(merge.name, merge.ops);
            }
        }
    }

    fn commit_entry(&mut self, name: String, ops: Vec<SceneOp>) {
        if ops.is_empty() {
            return;
        }
        for dropped in self.redo_stack.drain(..) {
            self.total_bytes = self.total_bytes.saturating_sub(dropped.bytes);
        }
        let entry = HistoryEntry::new(name, ops);
        self.total_bytes = self.total_bytes.saturating_add(entry.bytes);
        self.undo_stack.push_back(entry);
        self.enforce_limits();
    }

    fn enforce_limits(&mut self) {
        if self.options.max_steps > 0 {
            while self.undo_stack.len() > self.options.max_steps {
                if let Some(oldest) = self.undo_stack.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(oldest.bytes);
                }
            }
        }
        if self.options.max_bytes > 0 {
            while self.total_bytes > self.options.max_bytes {
                if let Some(oldest) = self.undo_stack.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(oldest.bytes);
                } else if !self.redo_stack.is_empty() {
                    let oldest_redo = self.redo_stack.remove(0);
                    self.total_bytes = self.total_bytes.saturating_sub(oldest_redo.bytes);
                } else {
                    break;
                }
            }
        }
    }

    fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.active_merge = None;
        self.total_bytes = 0;
    }
}

impl Scene3D {
    /// 启用场景撤销/重做历史记录（可重复调用以更新内存/步数上限）；
    /// 未启用时所有改动接口仅做一次空分支检查，零内存与拷贝开销。
    pub fn enable_history(&self, options: HistoryOptions) {
        let mut s = self.lock();
        if let Some(h) = s.history.as_mut() {
            h.options = options;
            h.enforce_limits();
        } else {
            s.history = Some(Box::new(HistoryState::new(options)));
        }
    }

    /// 关闭场景历史记录并立即释放所有已保存的历史快照内存
    pub fn disable_history(&self) {
        self.lock().history = None;
    }

    /// 场景历史记录是否已启用
    pub fn is_history_enabled(&self) -> bool {
        self.lock().history.is_some()
    }

    /// 事务包装：将闭包 `f` 中的所有场景改动合并为单步历史记录（名称为 `name`），
    /// 同时保证渲染线程看不到改到一半的中间状态；嵌套事务自动并入最外层事务。
    pub fn transaction<R>(&self, name: impl Into<String>, f: impl FnOnce(&Scene3D) -> R) -> R {
        let name = name.into();
        self.batch(|| {
            let active = {
                let mut s = self.lock();
                if let Some(h) = s.history.as_mut() {
                    h.begin_tx(name);
                    true
                } else {
                    false
                }
            };
            struct TxGuard<'a> {
                scene: &'a Scene3D,
                active: bool,
            }
            impl Drop for TxGuard<'_> {
                fn drop(&mut self) {
                    if self.active {
                        let mut s = self.scene.lock();
                        if let Some(h) = s.history.as_mut() {
                            h.end_tx();
                        }
                    }
                }
            }
            let _guard = TxGuard { scene: self, active };
            f(self)
        })
    }

    /// 开始一个连续改动合并组（如拖动手柄期间每帧改变换）：
    /// 期间每次改动照常立即刷新视口，调用 [`Self::end_merge`] 后合为单步历史记录。
    pub fn begin_merge(&self, name: impl Into<String>) {
        let mut s = self.lock();
        if let Some(h) = s.history.as_mut() {
            h.begin_merge(name.into());
        }
    }

    /// 结束当前连续改动合并组并提交为单步历史（期间若无实际改动则不产生历史步骤）
    pub fn end_merge(&self) {
        let mut s = self.lock();
        if let Some(h) = s.history.as_mut() {
            h.end_merge();
        }
    }

    /// 开着历史、但合并组已经被收掉了（拖动途中撤销、重做会先收尾当前合并组）：手柄据此结束这次拖动，
    /// 免得撤销后指针一动又接着拖、之后每帧各记一步
    #[cfg(feature = "gizmo")]
    pub(crate) fn merge_closed_externally(&self) -> bool {
        let s = self.lock();
        s.history.as_ref().is_some_and(|h| h.active_merge.is_none())
    }

    /// 放弃当前连续改动合并组：把组里记下的改动倒着撤回、不进历史（拖动手柄途中按 `Esc` 取消就用它），
    /// 撤销栈和重做栈都不动。组里有改动并撤回了返回 `true`；没开历史或组里没有改动时只关掉合并组，返回 `false`
    pub fn cancel_merge(&self) -> bool {
        let ops = {
            let mut s = self.lock();
            let Some(h) = s.history.as_mut() else { return false };
            match h.active_merge.take() {
                Some(m) if !m.ops.is_empty() => m.ops,
                _ => return false,
            }
        };
        let pending: Vec<_> = ops.iter().filter_map(|op| op.pending_mesh_rebuild(true)).collect();
        let prebuilt = build_pending_meshes(pending);
        self.batch(|| {
            let mut s = self.lock();
            for op in ops.iter().rev() {
                op.apply(&mut s, true, &prebuilt);
            }
            s.touch(Change::All);
            drop(s);
            for id in refinement_targets(&ops) {
                self.refine_subdivision(id);
            }
        });
        true
    }

    /// 撤销上一步场景改动：成功返回 `true` 并递增场景版本号、触发视口重画；无可撤销步骤时返回 `false`。
    pub fn undo(&self) -> bool {
        let pending = self.collect_pending_mesh_rebuilds(true);
        let prebuilt = build_pending_meshes(pending);
        self.batch(|| {
            let mut s = self.lock();
            let entry = {
                let Some(h) = s.history.as_mut() else { return false };
                h.end_merge();
                let Some(e) = h.undo_stack.pop_back() else { return false };
                e
            };
            for op in entry.ops.iter().rev() {
                op.apply(&mut s, true, &prebuilt);
            }
            s.touch(Change::All);
            let refine = refinement_targets(&entry.ops);
            if let Some(h) = s.history.as_mut() {
                h.redo_stack.push(entry);
            }
            drop(s);
            for id in refine {
                self.refine_subdivision(id);
            }
            true
        })
    }

    /// 重做已撤销的下一步场景改动：成功返回 `true` 并递增场景版本号、触发视口重画；无可重做步骤时返回 `false`。
    pub fn redo(&self) -> bool {
        let pending = self.collect_pending_mesh_rebuilds(false);
        let prebuilt = build_pending_meshes(pending);
        self.batch(|| {
            let mut s = self.lock();
            let entry = {
                let Some(h) = s.history.as_mut() else { return false };
                h.end_merge();
                let Some(e) = h.redo_stack.pop() else { return false };
                e
            };
            for op in &entry.ops {
                op.apply(&mut s, false, &prebuilt);
            }
            s.touch(Change::All);
            let refine = refinement_targets(&entry.ops);
            if let Some(h) = s.history.as_mut() {
                h.undo_stack.push_back(entry);
            }
            drop(s);
            for id in refine {
                self.refine_subdivision(id);
            }
            true
        })
    }

    fn collect_pending_mesh_rebuilds(&self, undo: bool) -> Vec<Rebuild> {
        let mut s = self.lock();
        let Some(h) = s.history.as_mut() else { return Vec::new() };
        h.end_merge();
        let entry = if undo { h.undo_stack.back() } else { h.redo_stack.last() };
        let Some(entry) = entry else { return Vec::new() };
        entry.ops.iter().filter_map(|op| op.pending_mesh_rebuild(undo)).collect()
    }

    /// 当前是否可以撤销
    pub fn can_undo(&self) -> bool {
        let s = self.lock();
        s.history
            .as_ref()
            .is_some_and(|h| !h.undo_stack.is_empty() || h.active_merge.as_ref().is_some_and(|m| !m.ops.is_empty()))
    }

    /// 当前是否可以重做
    pub fn can_redo(&self) -> bool {
        let s = self.lock();
        s.history.as_ref().is_some_and(|h| !h.redo_stack.is_empty())
    }

    /// 返回撤销栈中全部步骤的名称（从最早到最新，末尾为下一次 [`Self::undo`] 将撤销的步骤，便于菜单显示"撤销……"）
    pub fn history_names(&self) -> Vec<String> {
        let s = self.lock();
        let Some(h) = s.history.as_ref() else { return Vec::new() };
        let mut names: Vec<String> = h.undo_stack.iter().map(|e| e.name.clone()).collect();
        if let Some(m) = h.active_merge.as_ref()
            && !m.ops.is_empty()
        {
            names.push(m.name.clone());
        }
        names
    }

    /// 返回重做栈中全部步骤的名称（末尾为下一次 [`Self::redo`] 将重做的步骤）
    pub fn redo_names(&self) -> Vec<String> {
        let s = self.lock();
        let Some(h) = s.history.as_ref() else { return Vec::new() };
        h.redo_stack.iter().map(|e| e.name.clone()).collect()
    }

    /// 下一步将要撤销的操作名称
    pub fn undo_name(&self) -> Option<String> {
        let s = self.lock();
        let h = s.history.as_ref()?;
        if let Some(m) = h.active_merge.as_ref()
            && !m.ops.is_empty()
        {
            return Some(m.name.clone());
        }
        h.undo_stack.back().map(|e| e.name.clone())
    }

    /// 下一步将要重做的操作名称
    pub fn redo_name(&self) -> Option<String> {
        let s = self.lock();
        s.history.as_ref()?.redo_stack.last().map(|e| e.name.clone())
    }

    /// 清空全部撤销与重做栈（不改变场景当前状态，仍保持历史记录开启状态）
    pub fn clear_history(&self) {
        let mut s = self.lock();
        if let Some(h) = s.history.as_mut() {
            h.clear();
        }
    }

    /// 当前历史栈（撤销栈 + 重做栈）估算占用的内存字节数
    pub fn history_bytes(&self) -> usize {
        self.lock().history.as_ref().map_or(0, |h| h.total_bytes)
    }

    // ---- 可编辑网格与场景集成 ----

    /// 直接以 [`EditMesh`] 登记一份网格（保留其多边形拓扑缓存，同时按 `normal_mode` 生成渲染用 [`crate::MeshData`]）
    pub fn add_edit_mesh(&self, edit: EditMesh, normal_mode: NormalMode) -> MeshId {
        let (source, data) = EditSource::new(Arc::new(edit), normal_mode).evaluate(|| false).expect("无修改器网格直接转换");
        self.edit_scene(|s| {
            let id = MeshId(s.alloc_id());
            let v = s.next_version();
            let cached = Some(source);
            s.meshes.insert(id, MeshRecord::from_parts(Arc::clone(&data), v, cached.clone()));
            if s.history.is_some() {
                s.push_history("添加网格", SceneOp::AddMesh { id, data, edit_mesh: cached, stream: None });
            }
            s.touch(Change::Geometry);
            id
        })
    }

    /// 读取网格当前缓存的只读 [`EditMesh`] 快照（若尚未缓存则按当前 `MeshData` 现建一份但不修改场景）
    pub fn edit_mesh_snapshot(&self, id: MeshId) -> Option<Arc<EditMesh>> {
        let (cached, data) = {
            let s = self.lock();
            let rec = s.meshes.get(&id)?;
            (rec.edit_mesh.as_ref().map(|src| Arc::clone(&src.mesh)), Arc::clone(&rec.data))
        };
        Some(cached.unwrap_or_else(|| Arc::new(EditMesh::from_mesh(&data))))
    }

    /// 在闭包中编辑指定网格的 [`EditMesh`]（使用上次缓存的法线模式，首次编辑默认 `NormalMode::by_angle_deg(35.0)`）。
    ///
    /// 编辑在场景锁外完成；若闭包确实修改了拓扑或顶点，结束后自动转回 [`crate::MeshData`] 替换场景网格、更新缓存并记入历史。
    /// 闭包或修改器求值失败时保留原网格，不产生历史记录。
    /// 高细分先显示预算内曲面，后台补齐。拓扑增长超限时下调视口级数，保留输出级数。
    pub fn edit_mesh<R>(&self, id: MeshId, f: impl FnOnce(&mut EditMesh) -> Result<R, EditError>) -> Result<R, EditError> {
        self.edit_control(id, None, f)
    }

    /// 指定转换法线模式编辑网格的控制拓扑
    pub fn edit_mesh_with_normals<R>(&self, id: MeshId, normals: NormalMode, f: impl FnOnce(&mut EditMesh) -> Result<R, EditError>) -> Result<R, EditError> {
        self.edit_control(id, Some(normals), f)
    }

    fn edit_control<R>(&self, id: MeshId, normals: Option<NormalMode>, f: impl FnOnce(&mut EditMesh) -> Result<R, EditError>) -> Result<R, EditError> {
        let (data, cached, key) = {
            let s = self.lock();
            let rec = s.meshes.get(&id).ok_or(EditError::MissingMesh)?;
            (Arc::clone(&rec.data), rec.edit_mesh.clone(), rec.geometry_key())
        };
        let mut source = cached.clone().unwrap_or_else(|| EditSource::new(Arc::new(EditMesh::from_mesh(&data)), NormalMode::default()));
        let rev = source.mesh.revision();
        let result = f(Arc::make_mut(&mut source.mesh))?;
        let mode = normals.unwrap_or(source.normals);
        if source.mesh.revision() != rev || mode != source.normals {
            source.normals = mode;
            let (source, data) = source.interactive()?;
            let refine = source.needs_refinement();
            let action = EditAction::Control("编辑网格", cached.as_ref());
            self.publish_edit(id, key, None, EvaluatedMesh::new(source, data), action)?;
            if refine {
                self.refine_subdivision(id);
            }
        }
        Ok(result)
    }

    pub(crate) fn publish_edit(&self, id: MeshId, key: (u64, u64), ticket: Option<u64>, result: EvaluatedMesh, action: EditAction<'_>) -> Result<(), EditError> {
        let EvaluatedMesh { source, data, bvh, edit_bvh } = result;
        self.edit_scene(|s| {
            let version = s.next_version();
            let rec = s.meshes.get_mut(&id).ok_or(EditError::MissingMesh)?;
            let unchanged_control = matches!(action, EditAction::Control(_, Some(original))
                if rec.edit_mesh.as_ref().is_some_and(|current| current.same_as(original)));
            if (key != rec.geometry_key() && !unchanged_control) || ticket.is_some_and(|t| t != rec.evaluation) {
                return Err(EditError::Superseded);
            }
            let before_stream = rec.stream();
            rec.detach_stream();
            let prev_edit = rec.edit_mesh.replace(source.clone());
            let prev_data = std::mem::replace(&mut rec.data, Arc::clone(&data));
            rec.version = version;
            rec.evaluation = 0;
            rec.deformation = Default::default();
            rec.partial_writes.clear();
            rec.bvh = bvh;
            rec.edit_bvh = edit_bvh;
            if s.history.is_some() && !matches!(action, EditAction::Refine) {
                let name = match action {
                    EditAction::Edit(name) | EditAction::Control(name, _) => name,
                    EditAction::Bake => "应用细分",
                    EditAction::Refine => unreachable!(),
                };
                let keep = |src: &EditSource| src.subdivision.is_none() && src.estimated_bytes() <= LARGE_EDIT_MESH_BYTES;
                let merging = s.history.as_ref().is_some_and(|h| h.active_merge.is_some());
                let before_data = (prev_edit.as_ref().is_none_or(keep)
                    || merging && prev_edit.as_ref().is_some_and(|src| src.subdivision.is_some())).then_some(prev_data);
                // 应用细分只记输入与动作，避免高模拓扑把本次操作挤出历史预算。
                let bake = matches!(action, EditAction::Bake);
                let before_edit = prev_edit.map(EditSource::for_history);
                let after_edit = if bake { before_edit.clone() } else { Some(source.for_history()) };
                let after_data = (!bake && after_edit.as_ref().is_some_and(keep)).then_some(data);
                s.push_history(name, SceneOp::ReplaceMesh {
                    id, before_stream, before_data, before_edit, after_data, after_edit, bake,
                });
            }
            s.touch(Change::Geometry);
            Ok(())
        })
    }
}

// 事务可能多次替换同一个网格，重放完成后只对最后生效的版本发起一次补算。
fn refinement_targets(ops: &[SceneOp]) -> std::collections::BTreeSet<MeshId> {
    ops.iter().filter_map(|op| match op {
        SceneOp::ReplaceMesh { id, .. } => Some(*id),
        _ => None,
    }).collect()
}

/// 在场景锁外重建历史快照的显示网格。
fn build_pending_meshes(pending: Vec<Rebuild>) -> Vec<Rebuilt> {
    pending.into_iter().map(|request| {
        let result = request.run();
        (request, result)
    }).collect()
}
