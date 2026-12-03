//! 文字角色：只选角色，字号、粗细、颜色由外观决定（[`crate::parts::text`]）。

use aureole::prelude::*;
use aureole::theme::Part;

fn role<S: Into<String> + 'static>(content: impl IntoProp<S>, part: &'static Part) -> Element {
    text(content).style(&part.style())
}

/// 标题：页面、窗口里最大的字（辅助技术念成标题）
pub fn title<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Element {
    role(content, &crate::parts::text::TITLE).accessibility_role(Role::Heading)
}

/// 小标题：一段内容的标题（辅助技术念成标题）
pub fn heading<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Element {
    role(content, &crate::parts::text::HEADING).accessibility_role(Role::Heading)
}

/// 正文
pub fn body<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Element {
    role(content, &crate::parts::text::BODY)
}

/// 次要文字：说明、补充
pub fn muted<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Element {
    role(content, &crate::parts::text::MUTED)
}

/// 说明：最小的字，日期、版权这类
pub fn caption<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Element {
    role(content, &crate::parts::text::CAPTION)
}
