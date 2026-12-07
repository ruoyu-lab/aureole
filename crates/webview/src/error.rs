//! 等结果的操作（[`crate::Reply`]）失败的原因：网页还没打开、等的时候网页关了、脚本出错、DevTools 命令出错、
//! 结果的格式不对。

use std::fmt;

/// 等结果的操作失败的原因
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum WebError {
    /// 网页还没打开（视图没挂上、内核还没启动或者启动不了），或者已经关了
    NotOpen,
    /// 等结果的时候网页关了、换了文档、渲染进程退出了，或者内核关了
    Closed,
    /// 页面里的脚本出错了（抛了异常、Promise 被拒绝、结果转不成 JSON）
    Script(ScriptError),
    /// DevTools 协议的命令出错了（方法不存在、参数不对……）：`code` 和 `message` 是协议给的
    Protocol {
        /// 协议的错误码
        code: i64,
        /// 协议的错误说明
        message: String,
    },
    /// 结果是 JSON，但转不成要的类型；或者内核给的结果格式不对
    Data(String),
    /// 应用这边拒绝了：页面的来源不在允许的里面、没有这个名字的函数、内核不接受这个操作
    Refused(String),
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOpen => f.write_str("网页还没打开"),
            Self::Closed => f.write_str("等结果的时候网页关了"),
            Self::Script(error) => write!(f, "页面的脚本出错了：{error}"),
            Self::Protocol { code, message } => write!(f, "DevTools 命令出错了（{code}）：{message}"),
            Self::Data(reason) => write!(f, "结果的格式不对：{reason}"),
            Self::Refused(reason) => write!(f, "不接受：{reason}"),
        }
    }
}

impl std::error::Error for WebError {}

impl From<serde_json::Error> for WebError {
    fn from(error: serde_json::Error) -> Self {
        Self::Data(error.to_string())
    }
}

/// 页面的脚本出的错（[`WebError::Script`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ScriptError {
    /// 错误的说明（异常的 `message`，或者抛出来的值转成的文字）
    pub message: String,
    /// 出错的脚本的地址（执行的脚本是 `aureole://evaluate`）；不知道时是空的
    pub url: String,
    /// 出错的行（从 1 起）；不知道时是 0
    pub line: u32,
    /// 出错的列（从 1 起）；不知道时是 0
    pub column: u32,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if self.line > 0 {
            write!(f, "（{} 第 {} 行第 {} 列）", self.url, self.line, self.column)?;
        }
        Ok(())
    }
}
