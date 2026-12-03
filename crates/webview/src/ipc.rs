//! 浏览器进程（应用）和渲染进程（页面）之间的消息。两边都按 [`Message`] 读写，消息的名字、参数的排法只在这里定。
//!
//! | 消息 | 方向 | 做什么 |
//! |---|---|---|
//! | [`Message::Post`] | 页面 → 应用 | `aureole.postMessage(值)` |
//! | [`Message::Invoke`] | 页面 → 应用 | `aureole.invoke(名字, 参数)`：调应用登记的函数 |
//! | [`Message::Settle`] | 应用 → 页面 | 应用的函数算完了：兑现或者拒绝页面里那个 Promise |
//! | [`Message::Deliver`] | 应用 → 页面 | 应用发给页面的消息、事件（页面的来源对得上才交） |
//! | [`Message::Evaluate`] | 应用 → 页面 | 在这个框架里执行一段脚本 |
//! | [`Message::Finished`] | 页面 → 应用 | 脚本的结果（编号不是 0 时才回） |
//!
//! 值都是 JSON 文字：两边各自用 JSON 转成自己的值，不用内核的值类型（嵌套、数字的精度都不受它限制）。

use cef::{CefString, ImplListValue, ImplProcessMessage, ProcessMessage};

/// 一条消息
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Message {
    /// 页面发给应用：`json` 是发的值
    Post { json: String },
    /// 页面调应用的函数 `name`：`id` 是页面这边的编号（答复时带回去），`json` 是参数
    Invoke { id: i32, name: String, json: String },
    /// 应用的函数的结果：成功时 `text` 是返回值的 JSON，失败时是错误的说明
    Settle { id: i32, ok: bool, text: String },
    /// 应用发给页面：`event` 为空时是消息（`onmessage`），不然是这个名字的事件；
    /// `origins` 不空时页面的来源在里面才交
    Deliver { event: String, json: String, origins: Vec<String> },
    /// 执行脚本：`id` 是 0 时不要结果
    Evaluate { id: i32, script: String },
    /// 脚本的结果
    Finished { id: i32, outcome: Outcome },
}

/// 脚本执行的结果
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    /// 成功：结果的 JSON（`undefined` 算 `null`）
    Value(String),
    /// 出错了
    Error(crate::ScriptError),
    /// 结果等不到了：结果出来以前框架换了文档、关了
    Gone,
}

const POST: &str = "aureole.post";
const INVOKE: &str = "aureole.invoke";
const SETTLE: &str = "aureole.settle";
const DELIVER: &str = "aureole.deliver";
const EVALUATE: &str = "aureole.evaluate";
const FINISHED: &str = "aureole.finished";

/// [`Message::Finished`] 的第二个参数：结果是哪一种
const ERROR: i32 = 0;
const VALUE: i32 = 1;
const GONE: i32 = 2;

/// 写进参数表时用的值
enum Arg<'a> {
    Int(i32),
    Bool(bool),
    Text(&'a str),
}

impl Message {
    /// 转成内核的进程间消息
    pub(crate) fn to_cef(&self) -> Option<ProcessMessage> {
        let joined;
        let (name, args): (&str, Vec<Arg<'_>>) = match self {
            Self::Post { json } => (POST, vec![Arg::Text(json)]),
            Self::Invoke { id, name, json } => (INVOKE, vec![Arg::Int(*id), Arg::Text(name), Arg::Text(json)]),
            Self::Settle { id, ok, text } => (SETTLE, vec![Arg::Int(*id), Arg::Bool(*ok), Arg::Text(text)]),
            Self::Deliver { event, json, origins } => {
                joined = origins.join("\n");
                (DELIVER, vec![Arg::Text(event), Arg::Text(json), Arg::Text(&joined)])
            }
            Self::Evaluate { id, script } => (EVALUATE, vec![Arg::Int(*id), Arg::Text(script)]),
            Self::Finished { id, outcome: Outcome::Value(json) } => (FINISHED, vec![Arg::Int(*id), Arg::Int(VALUE), Arg::Text(json)]),
            Self::Finished { id, outcome: Outcome::Gone } => (FINISHED, vec![Arg::Int(*id), Arg::Int(GONE)]),
            Self::Finished { id, outcome: Outcome::Error(error) } => (
                FINISHED,
                vec![
                    Arg::Int(*id),
                    Arg::Int(ERROR),
                    Arg::Text(&error.message),
                    Arg::Text(&error.url),
                    Arg::Int(error.line as i32),
                    Arg::Int(error.column as i32),
                ],
            ),
        };
        let message = cef::process_message_create(Some(&CefString::from(name)))?;
        let list = message.argument_list()?;
        for (index, arg) in args.into_iter().enumerate() {
            match arg {
                Arg::Int(value) => list.set_int(index, value),
                Arg::Bool(value) => list.set_bool(index, i32::from(value)),
                Arg::Text(value) => list.set_string(index, Some(&CefString::from(value))),
            };
        }
        Some(message)
    }

    /// 从内核的进程间消息读出来；不是这里的消息时 `None`
    pub(crate) fn from_cef(message: &ProcessMessage) -> Option<Self> {
        let name = CefString::from(&message.name()).to_string();
        if !name.starts_with("aureole.") {
            return None;
        }
        let list = message.argument_list()?;
        let text = |index: usize| CefString::from(&list.string(index)).to_string();
        let int = |index: usize| list.int(index);
        let flag = |index: usize| list.bool(index) != 0;
        Some(match name.as_str() {
            POST => Self::Post { json: text(0) },
            INVOKE => Self::Invoke { id: int(0), name: text(1), json: text(2) },
            SETTLE => Self::Settle { id: int(0), ok: flag(1), text: text(2) },
            DELIVER => {
                let origins = text(2);
                Self::Deliver { event: text(0), json: text(1), origins: origins.split('\n').filter(|o| !o.is_empty()).map(str::to_owned).collect() }
            }
            EVALUATE => Self::Evaluate { id: int(0), script: text(1) },
            FINISHED if int(1) == VALUE => Self::Finished { id: int(0), outcome: Outcome::Value(text(2)) },
            FINISHED if int(1) == GONE => Self::Finished { id: int(0), outcome: Outcome::Gone },
            FINISHED => Self::Finished {
                id: int(0),
                outcome: Outcome::Error(crate::ScriptError { message: text(2), url: text(3), line: int(4).max(0) as u32, column: int(5).max(0) as u32 }),
            },
            _ => return None,
        })
    }
}
