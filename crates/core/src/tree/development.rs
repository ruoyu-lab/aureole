//! 开发重启只带走稳定的定位信息，不保存文本、预编辑串或密码字段的状态。
use std::collections::HashMap;
use serde_json::{Value, json};
use super::{NodeId, Tree, route::run_focus_callbacks};
use crate::{editor::EditorBlock, host::WindowTree, scroll::Request};

fn named(tree: &Tree) -> HashMap<String, NodeId> {
    let mut nodes = HashMap::new();
    for id in tree.nodes.keys() {
        if tree.nodes[id].exiting { continue; }
        let Some(name) = tree.nodes.name(id).filter(|s| !s.is_empty()) else { continue };
        // 重名不猜先后。键只在所在窗口内有效。
        nodes.entry(name.to_owned()).and_modify(|entry| *entry = None).or_insert(Some(id));
    }
    nodes.into_iter().filter_map(|(name, id)| Some((name, id?))).collect()
}

fn password(tree: &Tree, id: NodeId) -> bool {
    tree.nodes.kind::<EditorBlock>(id).is_some_and(EditorBlock::password)
}

#[doc(hidden)]
impl WindowTree {
    /// 保存有名字的滚动视口和当前焦点。借用期间（例如在帧钩子里重启）跳过这一份。
    pub fn development_state(&self) -> Option<String> {
        let tree = self.0.try_borrow().ok()?;
        let names = named(&tree);
        let mut offsets = serde_json::Map::new();
        let mut focused = None;
        for (name, id) in names {
            if password(&tree, id) { continue; }
            if let Some(scroll) = tree.nodes[id].scroll.as_ref() && !scroll.own {
                offsets.insert(name.clone(), json!(scroll.offset));
            }
            if Some(id) == tree.router.focused() {
                let selection = tree.nodes.kind::<EditorBlock>(id).and_then(EditorBlock::saved_selection);
                focused = Some(json!({"name":name,"ring":tree.is_focus_ring_visible(),"selection":selection}));
            }
        }
        if offsets.is_empty() && focused.is_none() { return None; }
        Some(json!({"scroll":offsets,"focus":focused}).to_string())
    }

    /// 恢复当前仍存在且唯一的元素。视口会把偏移夹到新内容范围内。
    pub fn restore_development_state(&self, source: &str) {
        let Ok(state) = serde_json::from_str::<Value>(source) else { return };
        let Ok(mut tree) = self.0.try_borrow_mut() else { return };
        let names = named(&tree);
        if let Some(scroll) = state["scroll"].as_object() {
            for (name, value) in scroll {
                let Some(&id) = names.get(name) else { continue };
                if !tree.nodes[id].scroll.as_ref().is_some_and(|s| !s.own) { continue; }
                if let Ok(target) = serde_json::from_value::<[f32; 2]>(value.clone())
                    && target.iter().all(|v| v.is_finite())
                {
                    tree.scroll_request(id, Request::To { target, animated: false });
                }
            }
        }
        let focus = &state["focus"];
        let Some(&id) = focus["name"].as_str().and_then(|name| names.get(name)) else { return };
        if tree.disabled(id) || !tree.focusable(id) || password(&tree, id) { return; }
        let callbacks = tree.focus_to(Some(id), focus["ring"].as_bool().unwrap_or(false));
        if let Some(editor) = tree.nodes.kind_mut::<EditorBlock>(id)
            && let Ok([anchor, caret]) = serde_json::from_value::<[usize; 2]>(focus["selection"].clone())
        {
            let text = editor.text();
            if text.is_char_boundary(anchor) && text.is_char_boundary(caret) {
                editor.select(anchor, caret);
            }
        }
        drop(tree);
        run_focus_callbacks(callbacks);
    }
}
