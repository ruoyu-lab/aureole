//! 不调用系统、各平台通用的纯逻辑：拼对话框的过滤器和命令行、文件网址的编码解码、通知的 XML、
//! 从注册表和 D-Bus 读回来的值怎么解释。放在这里是为了在任何平台上都能单元测试；
//! 某个平台用不到的函数在那个平台上不报"没用到"。
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::{DialogKind, DialogOptions, FileFilter};
use crate::NotificationResponse;

/// 去掉扩展名前面的点和空白，丢掉空的
pub fn clean_extensions(extensions: &[String]) -> Vec<String> {
    extensions.iter().map(|e| e.trim().trim_start_matches('.').to_owned()).filter(|e| !e.is_empty()).collect()
}

/// 对话框里显示的过滤器：去掉空的组；多于一组时在最前面加一组"所有支持的文件"（并集），默认选中它，
/// 和 macOS 上所有扩展名合在一起一致
pub fn dialog_filters(filters: &[FileFilter], all_name: &str) -> Vec<FileFilter> {
    let mut groups: Vec<FileFilter> = filters
        .iter()
        .map(|f| FileFilter { name: f.name.clone(), extensions: clean_extensions(&f.extensions) })
        .filter(|f| !f.extensions.is_empty())
        .collect();
    if groups.len() > 1 {
        let mut all: Vec<String> = Vec::new();
        for ext in groups.iter().flat_map(|f| &f.extensions) {
            if !all.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                all.push(ext.clone());
            }
        }
        groups.insert(0, FileFilter { name: all_name.to_owned(), extensions: all });
    }
    groups
}

/// Windows 文件对话框的过滤器（`COMDLG_FILTERSPEC` 的名字和模式）：`("文本 (*.txt; *.md)", "*.txt;*.md")`
pub fn windows_filter_specs(filters: &[FileFilter], all_name: &str) -> Vec<(String, String)> {
    dialog_filters(filters, all_name)
        .into_iter()
        .map(|f| {
            let patterns: Vec<String> = f.extensions.iter().map(|e| format!("*.{e}")).collect();
            let name = if f.name.trim().is_empty() { patterns.join("; ") } else { format!("{} ({})", f.name.trim(), patterns.join("; ")) };
            (name, patterns.join(";"))
        })
        .collect()
}

/// 不分大小写的通配符：`txt` → `*.[tT][xX][tT]`（门户和 zenity 的通配符分大小写）
pub fn case_insensitive_glob(extension: &str) -> String {
    let mut glob = String::from("*.");
    for c in extension.chars() {
        if c.is_ascii_alphabetic() {
            glob.push('[');
            glob.push(c.to_ascii_lowercase());
            glob.push(c.to_ascii_uppercase());
            glob.push(']');
        } else {
            glob.push(c);
        }
    }
    glob
}

/// XDG 门户的过滤器（D-Bus 类型 `a(sa(us))`）：每组是 (名字, [(0 表示通配符, 模式)])
pub fn portal_filters(filters: &[FileFilter], all_name: &str) -> Vec<(String, Vec<(u32, String)>)> {
    dialog_filters(filters, all_name)
        .into_iter()
        .map(|f| {
            let name = if f.name.trim().is_empty() { f.extensions.join(", ") } else { f.name.trim().to_owned() };
            (name, f.extensions.iter().map(|e| (0, case_insensitive_glob(e))).collect())
        })
        .collect()
}

/// 对话框没给标题时用的标题
pub fn default_title(kind: DialogKind, multiple: bool, chinese: bool) -> &'static str {
    match (kind, multiple, chinese) {
        (DialogKind::OpenFile, false, true) => "打开文件",
        (DialogKind::OpenFile, true, true) => "打开文件（可多选）",
        (DialogKind::OpenDirectory, _, true) => "选择文件夹",
        (DialogKind::Save, _, true) => "保存",
        (DialogKind::OpenFile, false, false) => "Open File",
        (DialogKind::OpenFile, true, false) => "Open Files",
        (DialogKind::OpenDirectory, _, false) => "Select Folder",
        (DialogKind::Save, _, false) => "Save",
    }
}

/// "所有支持的文件"这一组的名字
pub fn all_files_name(chinese: bool) -> &'static str {
    if chinese { "所有支持的文件" } else { "All supported files" }
}

/// 文件路径 → `file://` 网址：除了不需要转义的字符和 `/`，每个字节都写成 `%XX`
pub fn file_uri(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = {
        let text = path.to_string_lossy().replace('\\', "/");
        if text.starts_with('/') { text.into_bytes() } else { format!("/{text}").into_bytes() }
    };
    let mut uri = String::from("file://");
    for b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// `file://` 网址 → 路径。主机名只接受空的和 `localhost`；不是 `file://`、编码不对时是 `None`
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let bytes = percent_decode(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8(bytes).ok()?;
        // file:///C:/a → C:/a
        let text = match text.as_bytes() {
            [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => text[1..].to_owned(),
            _ => text,
        };
        Some(PathBuf::from(text))
    }
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    Some(out)
}

/// 门户请求对象的路径：`/org/freedesktop/portal/desktop/request/发送方/令牌`，
/// 发送方是连接的唯一名去掉开头的 `:`、点换成下划线（`:1.42` → `1_42`）
pub fn portal_request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{sender}/{token}")
}

/// 门户的父窗口标识：X11 窗口是 `x11:` 加十六进制的窗口号
pub fn portal_parent_x11(window: u64) -> String {
    format!("x11:{window:x}")
}

/// 用 zenity 弹对话框的参数
pub fn zenity_args(options: &DialogOptions, title: &str, all_name: &str) -> Vec<String> {
    let mut args = vec!["--file-selection".to_owned(), format!("--title={title}")];
    match options.kind {
        DialogKind::OpenDirectory => args.push("--directory".into()),
        DialogKind::Save => args.push("--save".into()),
        DialogKind::OpenFile => {
            if options.multiple {
                args.push("--multiple".into());
                args.push("--separator=\n".into());
            }
        }
    }
    let start = match (&options.directory, &options.file_name) {
        (Some(dir), Some(name)) if options.kind == DialogKind::Save => Some(dir.join(name).to_string_lossy().into_owned()),
        (None, Some(name)) if options.kind == DialogKind::Save => Some(name.clone()),
        // 结尾的 / 表示打开这个文件夹，而不是选中它
        (Some(dir), _) => Some(format!("{}/", dir.to_string_lossy().trim_end_matches('/'))),
        _ => None,
    };
    if let Some(start) = start {
        args.push(format!("--filename={start}"));
    }
    if options.kind != DialogKind::OpenDirectory {
        for f in dialog_filters(&options.filters, all_name) {
            let globs: Vec<String> = f.extensions.iter().map(|e| case_insensitive_glob(e)).collect();
            // zenity 的写法是"名字 | 模式 模式"，名字里不能有 |
            args.push(format!("--file-filter={} | {}", f.name.replace('|', "/").trim(), globs.join(" ")));
        }
    }
    args
}

/// 用 kdialog 弹对话框的参数。`parent` 是 X11 窗口号
pub fn kdialog_args(options: &DialogOptions, title: &str, parent: Option<u64>, all_name: &str) -> Vec<String> {
    let dir = options.directory.as_ref().map_or_else(|| ".".to_owned(), |d| d.to_string_lossy().into_owned());
    let mut args = Vec::new();
    match options.kind {
        DialogKind::OpenDirectory => args.extend(["--getexistingdirectory".to_owned(), dir]),
        DialogKind::OpenFile | DialogKind::Save => {
            let start = match (&options.file_name, options.kind) {
                (Some(name), DialogKind::Save) => Path::new(&dir).join(name).to_string_lossy().into_owned(),
                _ => dir,
            };
            let command = if options.kind == DialogKind::Save { "--getsavefilename" } else { "--getopenfilename" };
            args.extend([command.to_owned(), start]);
            // KDE 的写法：每行"模式 模式|名字"，不分大小写
            let filters: Vec<String> = dialog_filters(&options.filters, all_name)
                .iter()
                .map(|f| {
                    let patterns: Vec<String> = f.extensions.iter().map(|e| format!("*.{e}")).collect();
                    format!("{}|{}", patterns.join(" "), f.name.replace(['|', '\n'], " ").trim())
                })
                .collect();
            if !filters.is_empty() {
                args.push(filters.join("\n"));
            }
            if options.kind == DialogKind::OpenFile && options.multiple {
                args.extend(["--multiple".to_owned(), "--separate-output".to_owned()]);
            }
        }
    }
    args.extend(["--title".to_owned(), title.to_owned()]);
    if let Some(parent) = parent {
        args.extend(["--attach".to_owned(), parent.to_string()]);
    }
    args
}

/// zenity / kdialog 的输出：每行一个路径
pub fn parse_dialog_output(stdout: &str) -> Vec<PathBuf> {
    stdout.lines().map(|line| line.trim_end_matches('\r')).filter(|line| !line.is_empty()).map(PathBuf::from).collect()
}

/// XML 转义（通知的标题和正文）
pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // XML 1.0 不允许的控制字符去掉（换行、制表符保留）
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\t' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// 第 `index` 个动作按钮的标识（macOS 的类别、Windows 的激活参数都用它，点了之后原样送回来）
pub fn notification_action_id(index: usize) -> String {
    format!("aureole-action:{index}")
}

/// 送回来的标识是哪个按钮：动作按钮的标识，Linux 的 `default` 是点了通知本身。别的（系统自己的、划掉）是 `None`
pub fn notification_response(id: &str) -> Option<NotificationResponse> {
    match id {
        "default" | TOAST_CLICK => Some(NotificationResponse::Click),
        _ => id.strip_prefix("aureole-action:")?.parse().ok().map(NotificationResponse::Action),
    }
}

/// Windows 的通知被点了（不是按钮）时送回来的参数
const TOAST_CLICK: &str = "aureole-click";

/// Windows 通知（toast）的激活参数：`<回答>;<编号>;<附带的数据>`。
///
/// - 回答是 [`notification_response`] 认的标识：点通知本身是 `aureole-click`，按钮是 `aureole-action:<第几个>`；
/// - 编号是 `<发通知的进程>.<序号>`：同一个进程认得出是自己发的哪一条，别的进程发的（应用以前的运行）另外处理；
/// - 数据原样放在最后，可以有分号。
pub fn toast_arguments(response: &str, key: &str, data: &str) -> String {
    format!("{response};{key};{data}")
}

/// 读回来的 [`toast_arguments`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToastArguments<'a> {
    pub response: NotificationResponse,
    pub key: &'a str,
    pub data: &'a str,
}

/// 读 [`toast_arguments`]。回答不认识、三段不全时是 `None`
pub fn parse_toast_arguments(arguments: &str) -> Option<ToastArguments<'_>> {
    let mut parts = arguments.splitn(3, ';');
    let response = notification_response(parts.next()?)?;
    Some(ToastArguments { response, key: parts.next()?, data: parts.next()? })
}

/// Windows 通知（toast）的内容：标题一行、正文一行，可以带动作按钮。点通知本身和点按钮都激活前台，
/// 参数（[`toast_arguments`]，带上编号 `key` 和数据 `data`）原样送回来
pub fn toast_xml(title: &str, body: &str, actions: &[String], key: &str, data: &str) -> String {
    let buttons: String = actions
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let arguments = toast_arguments(&notification_action_id(index), key, data);
            format!("<action content=\"{}\" arguments=\"{}\" activationType=\"foreground\"/>", xml_escape(action), xml_escape(&arguments))
        })
        .collect();
    let actions = if buttons.is_empty() { String::new() } else { format!("<actions>{buttons}</actions>") };
    format!(
        "<toast launch=\"{}\" activationType=\"foreground\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual>{actions}</toast>",
        xml_escape(&toast_arguments(TOAST_CLICK, key, data)),
        xml_escape(title),
        xml_escape(body)
    )
}

/// Windows 通知激活器（COM 类）的 CLSID，由应用标识（包标识符）算出来：名字派生的 UUID 第 5 版（SHA-1），
/// 命名空间 `4bf37837-ec40-4b4c-a83f-df5682c24a18`，名字是标识的 UTF-8 字节。按 UUID 的书写顺序排成一个数，
/// 和 `GUID::from_u128` 收的一样。
///
/// 安装程序（`aureole-installer` 的 `notification_activator_clsid`）写进快捷方式和注册表的是同一个值，改了要两边一起改
pub fn notification_activator_clsid(app_id: &str) -> u128 {
    const NAMESPACE: [u8; 16] = [0x4b, 0xf3, 0x78, 0x37, 0xec, 0x40, 0x4b, 0x4c, 0xa8, 0x3f, 0xdf, 0x56, 0x82, 0xc2, 0x4a, 0x18];
    let mut name = NAMESPACE.to_vec();
    name.extend_from_slice(app_id.as_bytes());
    let digest = sha1(&name);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // 版本号 5、变体 10xx（RFC 9562）
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    u128::from_be_bytes(bytes)
}

/// SHA-1（FIPS 180-4），只用来派生名字 UUID，不当安全用途
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5a82_7999),
                20..40 => (b ^ c ^ d, 0x6ed9_eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (value, add) in state.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut out = [0u8; 20];
    for (bytes, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = value.to_be_bytes();
    }
    out
}

/// 等用户点的通知回调表最多保留多少条（三端一致，防止服务未回发关闭事件时无限增长）
pub const MAX_WAITING_NOTIFICATIONS: usize = 256;

/// 带上限的先进先出通知回调表：超过 `limit` 时淘汰最旧的一项，避免长时运行无限占用内存
pub struct BoundedWaiters<K, V> {
    entries: VecDeque<(K, V)>,
    limit: usize,
}

impl<K: Eq, V> BoundedWaiters<K, V> {
    /// 创建上限为 `limit` 的回调表
    pub fn new(limit: usize) -> Self {
        Self { entries: VecDeque::new(), limit }
    }

    /// 登记一条回调；若 `key` 已存在则先替换旧条目并移到队尾，超过上限时淘汰最旧的条目
    pub fn insert(&mut self, key: K, value: V) {
        if self.limit == 0 {
            self.entries.clear();
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.limit {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }

    /// 按键查询回调引用
    pub fn get(&self, key: &K) -> Option<&V> {
        self.entries.iter().find(|(k, _)| *k == *key).map(|(_, v)| v)
    }

    /// 按键移除并返回回调
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| *k == *key)?;
        self.entries.remove(pos).map(|(_, v)| v)
    }

    /// 当前登记的条目数
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 回调表是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Linux 下错误提示框外部工具的尝试顺序：KDE 优先 `kdialog`，其余桌面优先 `zenity`
pub fn linux_alert_tool_order(current_desktop: &str) -> [&'static str; 2] {
    if current_desktop.split(':').any(|d| d.eq_ignore_ascii_case("kde")) {
        ["kdialog", "zenity"]
    } else {
        ["zenity", "kdialog"]
    }
}

/// 用 `zenity` 弹错误提示框的参数（禁标记解析、参数带 `=` 避免消息以 `-` 开头被当作选项）
pub fn zenity_alert_args(title: &str, message: &str) -> Vec<String> {
    vec!["--error".into(), "--no-markup".into(), format!("--title={title}"), format!("--text={message}")]
}

/// 用 `kdialog` 弹错误提示框的参数
pub fn kdialog_alert_args(title: &str, message: &str) -> Vec<String> {
    vec!["--title".into(), title.to_owned(), "--error".into(), message.to_owned()]
}

/// 按 X11 根窗口 `_NET_CLIENT_LIST_STACKING`（规范约定为从后到前）把窗口下标重排为从前到后；
/// 未出现在叠放列表或没有 XID 的窗口保持原有相对顺序排在最后
pub fn sort_x11_windows_front_to_back(window_ids: &[Option<u64>], stacking_bottom_to_top: &[u64]) -> Vec<usize> {
    let top = stacking_bottom_to_top.len();
    let ranks: Vec<usize> = window_ids
        .iter()
        .map(|id| {
            id.and_then(|xid| stacking_bottom_to_top.iter().rposition(|&item| item == xid))
                .map(|pos| top - 1 - pos)
                .unwrap_or(usize::MAX)
        })
        .collect();
    let mut indices: Vec<usize> = (0..window_ids.len()).collect();
    indices.sort_by_key(|&i| ranks[i]);
    indices
}

/// X11 的 `WM_STATE` 最小化态常量（`IconicState`）
pub const X11_ICONIC_STATE: u64 = 3;

/// 判断 X11 窗口是否处于最小化/隐藏态（`_NET_WM_STATE_HIDDEN` 或 `WM_STATE == IconicState`）
pub fn x11_is_window_hidden(net_wm_states: &[u64], hidden_atom: u64, wm_state: Option<u64>) -> bool {
    (hidden_atom != 0 && net_wm_states.contains(&hidden_atom)) || wm_state == Some(X11_ICONIC_STATE)
}

/// X11 屏幕合成器选择原子名（`_NET_WM_CM_S<screen>`）
pub fn x11_cm_selection_name(screen: i32) -> String {
    format!("_NET_WM_CM_S{screen}")
}

/// Linux 通知（`org.freedesktop.Notifications.Notify`）的动作：两两一组（键、文字），`default` 是点通知本身
pub fn dbus_notification_actions(actions: &[String], default_label: &str) -> Vec<String> {
    let mut out = vec!["default".to_owned(), default_label.to_owned()];
    for (index, action) in actions.iter().enumerate() {
        out.push(notification_action_id(index));
        out.push(action.clone());
    }
    out
}

/// 注册表里的 `AppsUseLightTheme` / `SystemUsesLightTheme`（1 浅色、0 深色）→ 是不是深色；读不到时 `None`
pub fn dark_from_light_theme_value(value: Option<u32>) -> Option<bool> {
    value.map(|v| v == 0)
}

/// 注册表里的 `AccentColor`（0xAABBGGRR）→ RGB
pub fn rgb_from_abgr(value: u32) -> [u8; 3] {
    [value as u8, (value >> 8) as u8, (value >> 16) as u8]
}

/// 从 D-Bus 读回来的一项设置，换成和平台无关的形式
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    U32(u32),
    I32(i32),
    Bool(bool),
    F64(f64),
    Rgb([f64; 3]),
    Str(String),
    Other,
}

/// 桌面的外观设置（XDG 门户的 Settings 接口）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DesktopSettings {
    /// `org.freedesktop.appearance color-scheme`：0 没有偏好、1 深色、2 浅色
    pub color_scheme: Option<u32>,
    /// `org.freedesktop.appearance reduced-motion`：1 减少动态效果
    pub reduced_motion: Option<bool>,
    /// GNOME 的 `org.gnome.desktop.interface enable-animations`
    pub enable_animations: Option<bool>,
    /// KDE 的 `org.kde.kdeglobals.KDE AnimationDurationFactor`，0 是关掉动画
    pub animation_factor: Option<f64>,
    /// `org.freedesktop.appearance accent-color`
    pub accent: Option<[u8; 3]>,
    /// GNOME 的 `org.gnome.desktop.wm.preferences action-double-click-titlebar`
    pub title_bar_action: Option<crate::TitleBarAction>,
    /// GNOME 的 `org.gnome.desktop.wm.preferences` 里的 `button-layout`
    pub window_buttons: Option<crate::title_bar::WindowButtons>,
}

impl DesktopSettings {
    /// 什么都还没读到
    pub const EMPTY: Self =
        Self { color_scheme: None, reduced_motion: None, enable_animations: None, animation_factor: None, accent: None, title_bar_action: None, window_buttons: None };

    /// 记下一项设置，返回它是不是我们关心的
    pub fn apply(&mut self, namespace: &str, key: &str, value: &SettingValue) -> bool {
        let number = || match value {
            SettingValue::U32(v) => Some(*v as f64),
            SettingValue::I32(v) => Some(*v as f64),
            SettingValue::F64(v) => Some(*v),
            SettingValue::Str(s) => s.trim().parse().ok(),
            _ => None,
        };
        match (namespace, key) {
            ("org.freedesktop.appearance", "color-scheme") => self.color_scheme = number().map(|v| v as u32),
            ("org.freedesktop.appearance", "reduced-motion") => self.reduced_motion = number().map(|v| v != 0.0),
            ("org.freedesktop.appearance", "accent-color") => {
                self.accent = match value {
                    // 超出 0..=1 表示没有设置
                    SettingValue::Rgb(rgb) if rgb.iter().all(|c| (0.0..=1.0).contains(c)) => {
                        Some(rgb.map(|c| (c * 255.0).round() as u8))
                    }
                    _ => None,
                }
            }
            ("org.gnome.desktop.interface", "enable-animations") => {
                self.enable_animations = match value {
                    SettingValue::Bool(b) => Some(*b),
                    _ => None,
                }
            }
            ("org.kde.kdeglobals.KDE", "AnimationDurationFactor") => self.animation_factor = number(),
            ("org.gnome.desktop.wm.preferences", "action-double-click-titlebar") => {
                self.title_bar_action = match value {
                    SettingValue::Str(action) => Some(crate::TitleBarAction::from_gnome_setting(Some(action))),
                    _ => None,
                }
            }
            ("org.gnome.desktop.wm.preferences", "button-layout") => {
                self.window_buttons = match value {
                    SettingValue::Str(layout) => Some(crate::title_bar::WindowButtons::from_gnome_setting(layout)),
                    _ => None,
                }
            }
            _ => return false,
        }
        true
    }

    /// 深色（1）、浅色（2）；没有偏好或没读到时 `None`
    pub fn dark(&self) -> Option<bool> {
        match self.color_scheme {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => None,
        }
    }

    /// 任何一处说要减少动态效果
    pub fn is_motion_reduced(&self) -> bool {
        self.reduced_motion == Some(true) || self.enable_animations == Some(false) || self.animation_factor == Some(0.0)
    }
}

/// `GTK_THEME` 环境变量说的是不是深色主题（`Adwaita:dark`、`Foo-dark`）
pub fn gtk_theme_is_dark(theme: &str) -> bool {
    let theme = theme.to_ascii_lowercase();
    theme.ends_with(":dark") || theme.ends_with("-dark") || theme.ends_with("_dark")
}

/// 托盘所在的面板是不是深色的（深色时图标画成白色）。GNOME 的顶栏总是深色；其他桌面跟着系统外观，读不到时当作深色
pub fn linux_panel_dark(current_desktop: &str, dark: Option<bool>) -> bool {
    current_desktop.split(':').any(|d| d.eq_ignore_ascii_case("gnome")) || dark.unwrap_or(true)
}

/// RGBA（不预乘）→ StatusNotifierItem 要的 ARGB32（网络字节序）
pub fn argb_from_rgba(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [a, r, g, b]).collect()
}

/// 语言环境变量 → 语言标签：按 gettext 的顺序看 `LANGUAGE`、`LC_ALL`、`LC_MESSAGES`、`LANG`，
/// `zh_CN.UTF-8` 写成 `zh-CN`；`C`、`POSIX` 和空的跳过
pub fn language_from_env(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|key| {
        let value = get(key)?;
        // LANGUAGE 可以是用冒号隔开的列表；去掉编码和修饰（zh_CN.UTF-8@xxx）
        value.split(':').find_map(|item| {
            let (base, modifier) = item.split_once('@').unwrap_or((item, ""));
            let mut tag = base.split('.').next()?.trim().replace('_', "-");
            let language = tag.split('-').next()?;
            if !(2..=8).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic())
                || language.eq_ignore_ascii_case("posix") || tag.split('-').skip(1).any(|s| s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
            {
                return None;
            }
            // 文字系统影响阅读方向和选用哪一份文案，显式语言脚本优先。
            let script = match modifier.to_ascii_lowercase().as_str() {
                "latin" => "-Latn",
                "cyrillic" => "-Cyrl",
                "arabic" => "-Arab",
                _ => "",
            };
            if !script.is_empty() && !tag.split('-').nth(1).is_some_and(|s| s.len() == 4) {
                tag.insert_str(language.len(), script);
            }
            Some(tag)
        })
    })
}
