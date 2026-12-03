//! 轻提示：窗口底部中间的一句话，滑上来，2.6 秒后滑下去。不打断操作、不抢焦点，辅助技术会念出来。

/// 显示一条轻提示（在调用它的窗口里）。几条同时出现时往上叠
pub fn toast(text: impl Into<String>) {
    crate::host::push_toast(text.into());
}
