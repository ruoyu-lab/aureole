//! 在页面里执行脚本（浏览器进程这边）：发到框架所在的渲染进程执行（见 `renderer`），要结果的按编号等它回来。
//!
//! 结果是脚本最后一个表达式的值（和在开发者工具的控制台里输入一样）；是 Promise 的等它兑现。值转成 JSON 交回来
//! （`undefined` 是 `null`，函数、DOM 节点这类转不了的按 JSON 的规矩处理）。结果出来以前框架换了文档、网页关了、
//! 渲染进程退出了的，答复 [`WebError::Closed`]。

use std::collections::HashMap;

use crate::frames::{FrameId, WebFrame};
use crate::ipc::{Message, Outcome};
use crate::reply::{Reply, Responder, reply};
use crate::state::Shared;
use crate::{WebController, WebError};

/// 还在等结果的脚本（在 `Shared` 里，主线程上）：编号 -> 在哪个框架里、等的人
#[derive(Default)]
pub(crate) struct Evaluations {
    next: i32,
    pending: HashMap<i32, (FrameId, Responder<serde_json::Value>)>,
}

impl WebController {
    /// 在主框架里执行一段脚本，不要结果（页面的内容安全策略不拦它）。网页没打开时什么都不做
    pub fn run_script(&self, script: &str) {
        run(&self.shared, None, script);
    }

    /// 同 [`WebController::run_script`]，在编号是 `frame` 的框架里
    pub fn run_script_in(&self, frame: &FrameId, script: &str) {
        run(&self.shared, Some(frame), script);
    }

    /// 在主框架里执行一段脚本，等它的结果：最后一个表达式的值，是 Promise 的等它兑现，转成 JSON。
    /// 脚本抛了异常、Promise 被拒绝时是 [`WebError::Script`]
    pub fn evaluate(&self, script: &str) -> Reply<serde_json::Value> {
        evaluate(&self.shared, None, script)
    }

    /// 同 [`WebController::evaluate`]，在编号是 `frame` 的框架里
    pub fn evaluate_in(&self, frame: &FrameId, script: &str) -> Reply<serde_json::Value> {
        evaluate(&self.shared, Some(frame), script)
    }

    /// 页面里现在的所有框架（主框架在最前）；网页没打开时是空的
    pub fn frames(&self) -> Vec<WebFrame> {
        crate::frames::all(&self.shared)
    }
}

/// 在框架里执行脚本，不要结果（`None` 是主框架）
pub(crate) fn run(shared: &Shared, frame: Option<&FrameId>, script: &str) {
    if let Some(frame) = crate::frames::find(shared, frame) {
        crate::bridge::send(&frame, &Message::Evaluate { id: 0, script: script.to_owned() });
    }
}

fn evaluate(shared: &Shared, frame: Option<&FrameId>, script: &str) -> Reply<serde_json::Value> {
    let Some(frame) = crate::frames::find(shared, frame) else { return Reply::ready(Err(WebError::NotOpen)) };
    let (reply, responder) = reply();
    let target = WebFrame::of(&frame).id;
    let id = {
        let mut evaluations = shared.evaluations.borrow_mut();
        // 0 留给"不要结果"
        evaluations.next = evaluations.next.checked_add(1).unwrap_or(1);
        let id = evaluations.next;
        evaluations.pending.insert(id, (target, responder));
        id
    };
    crate::bridge::send(&frame, &Message::Evaluate { id, script: script.to_owned() });
    reply
}

/// 渲染进程交回了结果（主线程上）
pub(crate) fn finished(shared: &Shared, id: i32, outcome: Outcome) {
    let Some((_, responder)) = shared.evaluations.borrow_mut().pending.remove(&id) else { return };
    match outcome {
        Outcome::Value(json) => responder.respond(serde_json::from_str(&json).map_err(WebError::from)),
        Outcome::Error(error) => responder.respond(Err(WebError::Script(error))),
        // 放掉就是答复"网页关了"
        Outcome::Gone => drop(responder),
    }
}

/// 网页关了、渲染进程退出了：还在等的都等不到了
pub(crate) fn abandon(shared: &Shared) {
    let pending = std::mem::take(&mut shared.evaluations.borrow_mut().pending);
    drop(pending);
}

/// 框架 `frame` 开始加载新的文档：在旧文档里等的结果等不到了（渲染进程放掉旧的脚本环境时也会说，这里不等它）。
/// 主框架换文档时嵌进来的框架也都没了，全部等不到；而且内核常常给新文档换一个框架（编号变了），不能按编号找
pub(crate) fn document_changed(shared: &Shared, frame: &FrameId, main: bool) {
    let gone: Vec<_> = {
        let mut evaluations = shared.evaluations.borrow_mut();
        let ids: Vec<i32> = evaluations.pending.iter().filter(|(_, (target, _))| main || target == frame).map(|(id, _)| *id).collect();
        ids.into_iter().filter_map(|id| evaluations.pending.remove(&id)).collect()
    };
    drop(gone);
}
