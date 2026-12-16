//! 组件包内置文案与国际化配置：[`KitTexts`]、[`set_kit_texts`] 与 [`kit_texts`]。
//!
//! 默认提供简体中文文案（[`KitTexts::chinese`]），内置英文方案（[`KitTexts::english`]），
//! 支持按应用或测试线程实时覆写，所有依赖内置文案的组件自动响应式同步。

use std::cell::Cell;

use aureole::prelude::*;

/// 组件包内置界面文案与无障碍朗读文本，通过 [`set_kit_texts`] 在应用启动时或运行期覆写。
///
/// ```no_run
/// use aureole_kit::{KitTexts, set_kit_texts};
///
/// let mut texts = KitTexts::english();
/// texts.confirm = "Apply".into();
/// set_kit_texts(texts);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KitTexts {
    /// 确认对话框与输入对话框的默认确认按钮文字（默认 `"确定"`）
    pub confirm: String,
    /// 确认对话框与输入对话框的默认取消按钮文字（默认 `"取消"`）
    pub cancel: String,
    /// 对话框、抽屉、横幅与自绘窗口关闭按钮的无障碍与提示文字（默认 `"关闭"`）
    pub close: String,
    /// 自绘窗口最小化按钮的无障碍文字（默认 `"最小化"`）
    pub minimize: String,
    /// 自绘窗口最大化按钮的无障碍文字（默认 `"最大化"`）
    pub maximize: String,
    /// 自绘窗口已最大化时的还原无障碍文字（默认 `"还原"`）
    pub restore: String,
    /// 搜索框默认占位提示（默认 `"搜索"`）
    pub search: String,
    /// 搜索框清除按钮无障碍文字（默认 `"清除"`）
    pub clear: String,
    /// 代码块复制按钮未复制态文字（默认 `"复制"`）
    pub copy: String,
    /// 代码块复制按钮已复制态文字（默认 `"已复制"`）
    pub copied: String,
    /// 代码块复制按钮无障碍文字（默认 `"复制代码"`）
    pub copy_code: String,
    /// 分页上一页按钮无障碍文字（默认 `"上一页"`）
    pub previous_page: String,
    /// 分页下一页按钮无障碍文字（默认 `"下一页"`）
    pub next_page: String,
    /// 分页省略号无障碍文字（默认 `"更多页"`）
    pub more_pages: String,
    /// 分页页码按钮无障碍文字模板，支持 `{n}` 占位符（默认 `"第 {n} 页"`）
    pub page_label: String,
    /// 批量动作条已选计数模板，支持 `{n}` 占位符（默认 `"已选 {n} 项"`）
    pub selected_count: String,
    /// 批量动作条取消选择按钮文字（默认 `"取消选择"`）
    pub clear_selection: String,
    /// 全选默认文案（默认 `"全选"`）
    pub select_all: String,
    /// 加载指示器、骨架屏与树节点加载占位文字（默认 `"正在加载"`）
    pub loading: String,
    /// 快捷键录入框默认占位提示（默认 `"点击录入快捷键"`）
    pub shortcut_placeholder: String,
    /// 快捷键录入中提示文字（默认 `"请按下组合键…"`）
    pub shortcut_recording: String,
    /// 快捷键录入中无障碍文字（默认 `"正在录入快捷键，请按下组合键"`）
    pub shortcut_recording_label: String,
    /// 快捷键未设置时的无障碍文字（默认 `"未设置快捷键"`）
    pub shortcut_empty_label: String,
    /// 快捷键已设置时的无障碍文字模板，支持 `{chord}` 占位符（默认 `"快捷键 {chord}"`）
    pub shortcut_value_label: String,
    /// 快捷键清除按钮无障碍文字（默认 `"清除快捷键"`）
    pub clear_shortcut: String,
    /// 空格键在 macOS 快捷键展示中的名称（默认 `"空格"`）
    pub space_key: String,
    /// 命令面板弹窗无障碍标题（默认 `"命令"`）
    pub palette_title: String,
    /// 命令面板输入框占位提示（默认 `"搜索命令"`）
    pub palette_placeholder: String,
    /// 命令面板最近使用分组标题（默认 `"最近使用"`）
    pub palette_recent: String,
    /// 命令面板无匹配结果提示模板，支持 `{query}` 占位符（默认 `"没有找到“{query}”"`）
    pub palette_empty: String,
    /// 应用外壳页面在命令面板中的分组标题（默认 `"前往"`）
    pub palette_go_to: String,
    /// 应用外壳收起侧栏按钮文字（默认 `"收起侧栏"`）
    pub collapse_sidebar: String,
    /// 应用外壳展开侧栏按钮文字（默认 `"展开侧栏"`）
    pub expand_sidebar: String,
    /// 左右分栏分隔把手无障碍文字（默认 `"调整左右栏宽度"`）
    pub resize_horizontal: String,
    /// 上下分栏分隔把手无障碍文字（默认 `"调整上下栏高度"`）
    pub resize_vertical: String,
    /// 窄屏收起分栏返回按钮无障碍与提示文字（默认 `"返回"`）
    pub back: String,
    /// 面包屑折叠菜单触发按钮无障碍文字（默认 `"展开省略的路径"`）
    pub expand_breadcrumb: String,
    /// 必填文本表单项缺失提示模板，支持 `{label}` 占位符（默认 `"请填写{label}"`）
    pub required_fill: String,
    /// 必填选项表单项缺失提示模板，支持 `{label}` 占位符（默认 `"请选择{label}"`）
    pub required_select: String,
    /// 必填勾选表单项缺失提示模板，支持 `{label}` 占位符（默认 `"请勾选{label}"`）
    pub required_check: String,
    /// 步骤条「已完成」状态及任务列表勾选状态文字（默认 `"已完成"`）
    pub step_done: String,
    /// 步骤条「当前步骤」状态文字（默认 `"当前步骤"`）
    pub step_active: String,
    /// 步骤条「出错」状态文字（默认 `"出错"`）
    pub step_error: String,
    /// 步骤条「未开始」状态文字（默认 `"未开始"`）
    pub step_pending: String,
    /// 步骤条单项无障碍文字模板，支持 `{n}`、`{title}`、`{status}`（默认 `"第 {n} 步，{title}，{status}"`）
    pub step_label: String,
    /// 任务列表未完成项无障碍文字（默认 `"未完成"`）
    pub task_incomplete: String,
    /// Markdown 图片占位标签无障碍文字模板，支持 `{label}` 占位符（默认 `"图片：{label}"`）
    pub image_fallback: String,
    /// 组合框/多选下拉未选中时的默认占位提示（默认 `"请选择"`）
    pub select_placeholder: String,
    /// 组合框/多选下拉弹窗搜索框占位提示（默认 `"搜索选项"`）
    pub search_options: String,
    /// 组合框/多选下拉无匹配选项提示（默认 `"没有匹配的选项"`）
    pub no_options: String,
    /// 标签输入与多选胶囊移除按钮无障碍文字模板，支持 `{label}`（默认 `"移除 {label}"`）
    pub remove_item: String,
    /// 标签输入框默认占位提示（默认 `"输入后回车添加标签"`）
    pub tag_placeholder: String,
    /// 消息流未在底部时的跳转按钮文案（默认 `"回到底部"`）
    pub jump_to_latest: String,
    /// 消息流未在底部且有新消息时的按钮模板，支持 `{n}`（默认 `"{n} 条新消息"`）
    pub new_messages: String,
    /// 输入栏默认占位提示（默认 `"输入消息…"`）
    pub composer_placeholder: String,
    /// 输入栏发送按钮无障碍/提示文案（默认 `"发送"`）
    pub send: String,
    /// 输入栏停止生成按钮无障碍/提示文案（默认 `"停止"`）
    pub stop: String,
}

impl Default for KitTexts {
    fn default() -> Self {
        Self::chinese()
    }
}

impl KitTexts {
    /// 简体中文内置文案（默认）
    pub fn chinese() -> Self {
        Self {
            confirm: "确定".into(),
            cancel: "取消".into(),
            close: "关闭".into(),
            minimize: "最小化".into(),
            maximize: "最大化".into(),
            restore: "还原".into(),
            search: "搜索".into(),
            clear: "清除".into(),
            copy: "复制".into(),
            copied: "已复制".into(),
            copy_code: "复制代码".into(),
            previous_page: "上一页".into(),
            next_page: "下一页".into(),
            more_pages: "更多页".into(),
            page_label: "第 {n} 页".into(),
            selected_count: "已选 {n} 项".into(),
            clear_selection: "取消选择".into(),
            select_all: "全选".into(),
            loading: "正在加载".into(),
            shortcut_placeholder: "点击录入快捷键".into(),
            shortcut_recording: "请按下组合键…".into(),
            shortcut_recording_label: "正在录入快捷键，请按下组合键".into(),
            shortcut_empty_label: "未设置快捷键".into(),
            shortcut_value_label: "快捷键 {chord}".into(),
            clear_shortcut: "清除快捷键".into(),
            space_key: "空格".into(),
            palette_title: "命令".into(),
            palette_placeholder: "搜索命令".into(),
            palette_recent: "最近使用".into(),
            palette_empty: "没有找到“{query}”".into(),
            palette_go_to: "前往".into(),
            collapse_sidebar: "收起侧栏".into(),
            expand_sidebar: "展开侧栏".into(),
            resize_horizontal: "调整左右栏宽度".into(),
            resize_vertical: "调整上下栏高度".into(),
            back: "返回".into(),
            expand_breadcrumb: "展开省略的路径".into(),
            required_fill: "请填写{label}".into(),
            required_select: "请选择{label}".into(),
            required_check: "请勾选{label}".into(),
            step_done: "已完成".into(),
            step_active: "当前步骤".into(),
            step_error: "出错".into(),
            step_pending: "未开始".into(),
            step_label: "第 {n} 步，{title}，{status}".into(),
            task_incomplete: "未完成".into(),
            image_fallback: "图片：{label}".into(),
            select_placeholder: "请选择".into(),
            search_options: "搜索选项".into(),
            no_options: "没有匹配的选项".into(),
            remove_item: "移除 {label}".into(),
            tag_placeholder: "输入后回车添加标签".into(),
            jump_to_latest: "回到底部".into(),
            new_messages: "{n} 条新消息".into(),
            composer_placeholder: "输入消息…".into(),
            send: "发送".into(),
            stop: "停止".into(),
        }
    }

    /// 英文内置文案
    pub fn english() -> Self {
        Self {
            confirm: "OK".into(),
            cancel: "Cancel".into(),
            close: "Close".into(),
            minimize: "Minimize".into(),
            maximize: "Maximize".into(),
            restore: "Restore".into(),
            search: "Search".into(),
            clear: "Clear".into(),
            copy: "Copy".into(),
            copied: "Copied".into(),
            copy_code: "Copy code".into(),
            previous_page: "Previous page".into(),
            next_page: "Next page".into(),
            more_pages: "More pages".into(),
            page_label: "Page {n}".into(),
            selected_count: "{n} selected".into(),
            clear_selection: "Clear selection".into(),
            select_all: "Select all".into(),
            loading: "Loading".into(),
            shortcut_placeholder: "Click to record shortcut".into(),
            shortcut_recording: "Press shortcut…".into(),
            shortcut_recording_label: "Recording shortcut, press key combination".into(),
            shortcut_empty_label: "No shortcut set".into(),
            shortcut_value_label: "Shortcut {chord}".into(),
            clear_shortcut: "Clear shortcut".into(),
            space_key: "Space".into(),
            palette_title: "Commands".into(),
            palette_placeholder: "Search commands".into(),
            palette_recent: "Recent".into(),
            palette_empty: "No results for \"{query}\"".into(),
            palette_go_to: "Go to".into(),
            collapse_sidebar: "Collapse sidebar".into(),
            expand_sidebar: "Expand sidebar".into(),
            resize_horizontal: "Resize columns".into(),
            resize_vertical: "Resize rows".into(),
            back: "Back".into(),
            expand_breadcrumb: "Show hidden path items".into(),
            required_fill: "Please enter {label}".into(),
            required_select: "Please select {label}".into(),
            required_check: "Please check {label}".into(),
            step_done: "Completed".into(),
            step_active: "Current step".into(),
            step_error: "Error".into(),
            step_pending: "Pending".into(),
            step_label: "Step {n}, {title}, {status}".into(),
            task_incomplete: "Incomplete".into(),
            image_fallback: "Image: {label}".into(),
            select_placeholder: "Select…".into(),
            search_options: "Search options…".into(),
            no_options: "No matching options".into(),
            remove_item: "Remove {label}".into(),
            tag_placeholder: "Add a tag and press Enter".into(),
            jump_to_latest: "Jump to latest".into(),
            new_messages: "{n} new messages".into(),
            composer_placeholder: "Type a message…".into(),
            send: "Send".into(),
            stop: "Stop".into(),
        }
    }

    /// 格式化分页页码朗读文字
    pub fn format_page(&self, page: usize) -> String {
        self.page_label.replace("{n}", &page.to_string())
    }

    /// 格式化批量动作条已选计数文字
    pub fn format_selected_count(&self, count: usize) -> String {
        self.selected_count.replace("{n}", &count.to_string())
    }

    /// 格式化命令面板无匹配结果提示文字
    pub fn format_palette_empty(&self, query: &str) -> String {
        self.palette_empty.replace("{query}", query)
    }

    /// 格式化快捷键已设置时的无障碍朗读文字
    pub fn format_shortcut_value(&self, chord: &str) -> String {
        self.shortcut_value_label.replace("{chord}", chord)
    }

    /// 格式化必填文本项缺失提示文字
    pub fn format_required_fill(&self, label: &str) -> String {
        self.required_fill.replace("{label}", label)
    }

    /// 格式化必填选择项缺失提示文字
    pub fn format_required_select(&self, label: &str) -> String {
        self.required_select.replace("{label}", label)
    }

    /// 格式化必填勾选项缺失提示文字
    pub fn format_required_check(&self, label: &str) -> String {
        self.required_check.replace("{label}", label)
    }

    /// 格式化步骤条单项无障碍朗读文字
    pub fn format_step(&self, number: usize, title: &str, status: &str) -> String {
        self.step_label.replace("{n}", &number.to_string()).replace("{title}", title).replace("{status}", status)
    }

    /// 格式化图片占位标签无障碍朗读文字
    pub fn format_image_fallback(&self, label: &str) -> String {
        self.image_fallback.replace("{label}", label)
    }

    /// 格式化移除胶囊项无障碍朗读文字
    pub fn format_remove_item(&self, label: &str) -> String {
        self.remove_item.replace("{label}", label)
    }

    /// 格式化消息流新消息数文案
    pub fn format_new_messages(&self, count: usize) -> String {
        self.new_messages.replace("{n}", &count.to_string())
    }
}

thread_local! {
    static TEXTS: Cell<Option<Signal<KitTexts>>> = const { Cell::new(None) };
}

fn texts_signal() -> Signal<KitTexts> {
    TEXTS.with(|cell| {
        cell.get().unwrap_or_else(|| {
            let s = aureole::detached(|| signal(KitTexts::default()));
            cell.set(Some(s));
            s
        })
    })
}

/// 覆写当前线程（UI 主线程）的组件包内置文案；已挂载且依赖内置文案的组件会立刻响应式刷新
pub fn set_kit_texts(texts: KitTexts) {
    texts_signal().set(texts);
}

/// 读取当前生效的组件包内置文案，响应式（在绑定或 `memo` 中调用会自动订阅 [`set_kit_texts`] 更新）
pub fn kit_texts() -> KitTexts {
    texts_signal().get()
}

/// 读取当前内置文案的某一项（避免克隆整个结构体），响应式
pub(crate) fn with_kit_texts<R>(f: impl FnOnce(&KitTexts) -> R) -> R {
    texts_signal().with(f)
}
