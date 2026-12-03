//! 记住的东西：工具窗口的位置和大小（按显示器分开记），左栏的宽，时间线收没收起来。存在用户的配置目录里的一个 JSON 文件
//! （macOS 是 `~/Library/Application Support/Aureole/devtools.json`，Windows 是 `%APPDATA%\Aureole\devtools.json`，
//! 别的是 `$XDG_CONFIG_HOME/aureole/devtools.json` 或者 `~/.config/aureole/devtools.json`）。
//!
//! 按显示器分开记：窗口在哪个显示器上，就记在那个显示器名下，同时记下"最后在哪个"。下次打开先用最后那个显示器的；
//! 那个显示器没接着（例如笔记本拔了外接的显示器）时用接着的显示器里记过的，都没有时由系统决定。

use std::collections::BTreeMap;
use std::path::PathBuf;

use aureole::DisplayInfo;
use serde_json::{Map, Value, json};

/// 窗口在一个显示器上的位置和大小：左上角 x、y，内容区的宽、高（逻辑像素）
pub type Frame = [f32; 4];

/// 记住的全部
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// 每个显示器上窗口的位置和大小，键是 [`Screen::key`]
    pub frames: BTreeMap<String, Frame>,
    /// 最后在哪个显示器上
    pub last: Option<String>,
    /// 结构页左栏的宽
    pub left_width: Option<f32>,
    /// 信号页左栏的宽（结构页的是 `left_width`）
    pub signals_left_width: Option<f32>,
    /// 控制台页左栏的宽
    pub console_left_width: Option<f32>,
    /// 控制台左边（盯着的值）开着
    pub console_sidebar: Option<bool>,
    /// 时间线显示着（没记过时显示）
    pub timeline: Option<bool>,
}

/// 环境变量：换存的文件（测试、同时开几份时用）
pub const FILE_VAR: &str = "AUREOLE_DEVTOOLS_SETTINGS";

/// 存的文件
pub fn path() -> Option<PathBuf> {
    if let Some(file) = std::env::var_os(FILE_VAR) {
        return Some(PathBuf::from(file));
    }
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let dir = if cfg!(target_os = "macos") {
        home()?.join("Library/Application Support/Aureole")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?).join("Aureole")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".config")))?.join("aureole")
    };
    Some(dir.join("devtools.json"))
}

/// 一个显示器：认它的键、在桌面上的位置和大小、是不是主显示器
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    /// 认显示器：名字和大小、缩放、位置（同一个型号的两个显示器名字一样时也分得开）
    pub key: String,
    /// 左上角
    pub position: [f32; 2],
    /// 宽和高
    pub size: [f32; 2],
    /// 主显示器
    pub primary: bool,
}

impl From<&DisplayInfo> for Screen {
    fn from(d: &DisplayInfo) -> Self {
        let ([w, h], [x, y]) = (d.size, d.position);
        Self { key: format!("{} {w}×{h}@{} ({x},{y})", d.name, d.scale_factor), position: d.position, size: d.size, primary: d.primary }
    }
}

/// 接着的显示器
pub fn screens() -> Vec<Screen> {
    aureole::displays().iter().map(Screen::from).collect()
}

impl Settings {
    /// 读存的；没有、读不懂时是空的
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    /// 从 JSON 读
    pub fn parse(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else { return Self::default() };
        let number = |v: &Value| v.as_f64().map(|n| n as f32);
        let frames = value
            .get("frames")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(key, v)| {
                        let list = v.as_array()?;
                        let n: Vec<f32> = list.iter().filter_map(number).collect();
                        (n.len() == 4).then(|| (key.clone(), [n[0], n[1], n[2], n[3]]))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            frames,
            last: value.get("last").and_then(Value::as_str).map(str::to_owned),
            left_width: value.get("left_width").and_then(number),
            signals_left_width: value.get("signals_left_width").and_then(number),
            console_left_width: value.get("console_left_width").and_then(number),
            console_sidebar: value.get("console_sidebar").and_then(Value::as_bool),
            timeline: value.get("timeline").and_then(Value::as_bool),
        }
    }

    /// 写成 JSON
    pub fn to_json(&self) -> String {
        let frames: Map<String, Value> = self.frames.iter().map(|(k, f)| (k.clone(), json!(f))).collect();
        let value = json!({
            "frames": frames,
            "last": self.last,
            "left_width": self.left_width,
            "signals_left_width": self.signals_left_width,
            "console_left_width": self.console_left_width,
            "console_sidebar": self.console_sidebar,
            "timeline": self.timeline,
        });
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }

    /// 存起来（写不了时记一条日志，不打扰用户）
    pub fn save(&self) {
        let Some(path) = path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(error) = std::fs::write(&path, self.to_json()) {
            let _ = error;
        }
    }

    /// 打开时先用的：最后那个显示器上的（还没看到接着哪些显示器）
    pub fn last_frame(&self) -> Option<Frame> {
        self.frames.get(self.last.as_ref()?).copied()
    }

    /// 窗口开了、知道接着哪些显示器以后该用的：最后那个显示器还接着就是它的，不然是接着的显示器里记过的
    /// （主显示器优先）。`None` 是不用动
    pub fn frame_for(&self, screens: &[Screen]) -> Option<Frame> {
        let present = |key: &str| screens.iter().any(|d| d.key == key);
        if self.last.as_deref().is_some_and(present) {
            return None;
        }
        let mut connected: Vec<&Screen> = screens.iter().collect();
        connected.sort_by_key(|d| !d.primary);
        connected.into_iter().find_map(|d| self.frames.get(&d.key).copied())
    }

    /// 窗口挪了、改了大小：记在它中心所在的显示器名下（不在任何显示器上时不记）
    pub fn remember(&mut self, screens: &[Screen], frame: Frame) -> bool {
        let center = [frame[0] + frame[2] / 2.0, frame[1] + frame[3] / 2.0];
        let inside = |d: &&Screen| center[0] >= d.position[0] && center[0] < d.position[0] + d.size[0] && center[1] >= d.position[1] && center[1] < d.position[1] + d.size[1];
        let Some(display) = screens.iter().find(inside) else { return false };
        let key = display.key.clone();
        let changed = self.frames.get(&key) != Some(&frame) || self.last.as_ref() != Some(&key);
        self.frames.insert(key.clone(), frame);
        self.last = Some(key);
        changed
    }
}
