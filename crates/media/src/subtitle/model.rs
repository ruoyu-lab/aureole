//! 字幕在文件、媒体源、时间索引和显示层之间共用的表示。一次采样只复制时间和共享引用。
use crate::MediaTime;
use aureole_core::Color;
use std::sync::Arc;

/// 主字幕与副字幕。两者使用相同的选轨、延迟、样式和查询接口。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubtitleSlot {
    /// 默认显示在下面。
    Primary,
    /// 双语时显示在主字幕上方。
    Secondary,
}

/// 字幕的格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SubtitleFormat {
    /// SubRip 或纯文字。
    Srt,
    /// WebVTT。
    WebVtt,
    /// ASS / SSA。
    Ass,
    /// 蓝光 PGS。
    Pgs,
    /// DVD 子画面（VobSub）。
    Dvd,
}

/// 轨道描述。内嵌字幕的初始化信息只保存一份。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleTrack {
    /// 格式。
    pub format: SubtitleFormat,
    /// 文件声明的语言。
    pub language: Option<String>,
    /// 轨道名或文件名。
    pub name: Option<String>,
    /// 是否来自外挂文件。
    pub external: bool,
    /// 编码私有数据，如 Matroska 的 ASS 样式表或 DVD 调色板。
    pub config: Arc<[u8]>,
}

impl SubtitleTrack {
    /// 新建空配置的内嵌轨。
    pub fn new(format: SubtitleFormat) -> Self {
        Self { format, language: None, name: None, external: false, config: Arc::default() }
    }

    /// 优先用轨道名，其次为语言和序号。
    pub fn label(&self, index: usize) -> String {
        self.name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.language.as_deref().and_then(crate::info::language_name))
            .unwrap_or_else(|| format!("字幕 {}", index + 1))
    }
}

/// 一次显示的内容，时间区间左闭右开。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleCue {
    /// 开始时间。
    pub start: MediaTime,
    /// 结束时间。
    pub end: MediaTime,
    /// 多段文字或位图。
    pub content: SubtitleContent,
}

impl SubtitleCue {
    /// 构造一条不带样式的文字字幕。
    pub fn text(start: MediaTime, end: MediaTime, text: impl Into<Arc<str>>) -> Self {
        let run = SubtitleRun { text: text.into(), ..Default::default() };
        Self::styled(start, end, SubtitleText { runs: vec![run], ..Default::default() })
    }

    /// 构造带样式和定位的文字字幕。
    pub fn styled(start: MediaTime, end: MediaTime, text: SubtitleText) -> Self {
        Self { start, end, content: SubtitleContent::Text(Arc::new(text)) }
    }

    /// 提取纯文字，位图没有文字。
    pub fn plain_text(&self) -> Option<String> {
        let SubtitleContent::Text(text) = &self.content else { return None };
        Some(text.runs.iter().map(|run| run.text.as_ref()).collect())
    }
}

/// 字幕负载。
#[derive(Clone, Debug)]
pub enum SubtitleContent {
    /// 同一位置的多段文字。
    Text(Arc<SubtitleText>),
    /// 一个显示集里的图片按顺序叠放。空集清屏。
    Bitmap(Arc<[SubtitleBitmap]>),
}

// 播放时每次时钟更新都要比较可见集合。相同的共享引用不用遍历文字段、动画和像素。
impl PartialEq for SubtitleContent {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => Arc::ptr_eq(a, b) || a == b,
            (Self::Bitmap(a), Self::Bitmap(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }
}

/// 画面上的一张可延迟展开的图片，坐标以原始画面左上角为原点。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleBitmap {
    /// 原始画面的宽、高。
    pub canvas: [u32; 2],
    /// 左上角的 x、y。
    pub origin: [u32; 2],
    /// 位图的宽、高。
    pub size: [u32; 2],
    /// 按需展开为直通透明度 RGBA8 的像素。
    pub pixels: super::SubtitlePixels,
}

/// 字幕样式的可选覆盖。字号及装饰尺寸在 ASS 中用脚本坐标，用户偏好用逻辑像素。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubtitleStyle {
    /// 字体族，可用逗号分隔回退字体。
    pub family: Option<Arc<str>>,
    /// 字号。
    pub size: Option<f32>,
    /// 字重，400 为常规。
    pub weight: Option<f32>,
    /// 斜体。
    pub italic: Option<bool>,
    /// 下划线。
    pub underline: Option<bool>,
    /// 删除线。
    pub strike: Option<bool>,
    /// 字距。
    pub spacing: Option<f32>,
    /// 文字颜色。
    pub color: Option<Color>,
    /// 卡拉 OK 尚未唱到的部分的颜色。
    pub secondary: Option<Color>,
    /// 描边颜色。
    pub outline: Option<Color>,
    /// 描边宽度。
    pub outline_width: Option<f32>,
    /// 阴影颜色。
    pub shadow: Option<Color>,
    /// 阴影偏移。
    pub shadow_offset: Option<[f32; 2]>,
    /// 背景色，透明表示无背景。
    pub background: Option<Color>,
    /// 顺时针旋转的角度。
    pub rotation: Option<f32>,
    /// 横纵方向缩放，1 表示原尺寸。
    pub scale: Option<[f32; 2]>,
}

impl SubtitleStyle {
    /// 用指定样式中非空的字段覆盖当前样式。
    pub fn apply(&mut self, other: &Self) {
        macro_rules! fields {
            ($($field:ident),*) => { $(if other.$field.is_some() { self.$field.clone_from(&other.$field); })* };
        }
        fields!(
            family,
            size,
            weight,
            italic,
            underline,
            strike,
            spacing,
            color,
            secondary,
            outline,
            outline_width,
            shadow,
            shadow_offset,
            background,
            rotation,
            scale
        );
    }
}

/// 每个字幕位置独立的显示偏好，跨换源保留。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitlePreferences {
    /// 正值延后，负值提前。
    pub delay: MediaTime,
    /// 相对于原排版的字号倍数。
    pub font_scale: f32,
    /// 显示位置平移，单位为逻辑像素。
    pub offset: [f32; 2],
    /// 强制覆盖文件中对应的样式。
    pub style: SubtitleStyle,
    /// 忽略作者的文字样式和定位，使用自动排版。
    pub plain: bool,
}

impl Default for SubtitlePreferences {
    fn default() -> Self {
        Self { delay: MediaTime::ZERO, font_scale: 1.0, offset: [0.0; 2], style: SubtitleStyle::default(), plain: false }
    }
}

/// 有统一位置和时间线的一组文字。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubtitleText {
    /// 按阅读顺序排列的文字段，换行用换行符。
    pub runs: Vec<SubtitleRun>,
    /// 排版与定位。
    pub placement: SubtitlePlacement,
    /// 图层，较大的后绘制。
    pub layer: i32,
    /// 相对于字幕开始的透明度关键帧，值在 0 到 1 之间。
    pub opacity: Vec<(MediaTime, f32)>,
    /// 运动的终点和相对时间区间，起点是定位坐标。
    pub motion: Option<SubtitleMotion>,
}

/// 排版参数。显式坐标在参考画布中计算，默认画布为宽高均为 1 的归一化区域。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitlePlacement {
    /// 参考画布大小。未指定时用归一化坐标。
    pub canvas: Option<[f32; 2]>,
    /// 文字框锚点相对框左上角的位置，0 为起点，1 为终点。
    pub anchor: [f32; 2],
    /// 锚点在画面上的横、纵坐标，缺省按锚点、边距和碰撞自动排布。
    pub position: [Option<f32>; 2],
    /// 左、右和垂直边距。
    pub margins: [f32; 3],
    /// 最大宽度占画面宽度的比例。
    pub width: f32,
    /// 行内对齐，0 左、0.5 中、1 右。
    pub align: f32,
    /// WebVTT 行号，负数从底部数。
    pub line: Option<i32>,
    /// WebVTT 区域。
    pub region: Option<Arc<SubtitleRegion>>,
    /// 是否自动换行。
    pub wrap: bool,
    /// 竖排的列方向，true 从右向左。
    pub vertical: Option<bool>,
    /// 旋转中心。
    pub origin: Option<[f32; 2]>,
    /// 矩形裁剪范围，左上与右下坐标。
    pub clip: Option<[f32; 4]>,
}

impl Default for SubtitlePlacement {
    fn default() -> Self {
        Self {
            canvas: None,
            anchor: [0.5, 1.0],
            position: [None; 2],
            margins: [0.0; 3],
            width: 0.9,
            align: 0.5,
            line: None,
            region: None,
            wrap: true,
            vertical: None,
            origin: None,
            clip: None,
        }
    }
}

/// WebVTT 区域。宽度和锚点均为 0 到 1 的比例。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleRegion {
    /// 区域标识。
    pub id: String,
    /// 区域宽度。
    pub width: f32,
    /// 可显示行数。
    pub lines: u16,
    /// 区域内部的锚点。
    pub anchor: [f32; 2],
    /// 锚点相对视口的位置。
    pub viewport: [f32; 2],
    /// 新字幕从下方进入。
    pub scroll: bool,
}

/// 内容或样式变化处分段。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubtitleRun {
    /// 文字。
    pub text: Arc<str>,
    /// 原始样式。
    pub style: SubtitleStyle,
    /// 相对整条字幕的卡拉 OK 区间。
    pub karaoke: Option<Karaoke>,
    /// 依次叠加的样式变换。
    pub transforms: Arc<[SubtitleTransform]>,
    /// 说话者。
    pub voice: Option<Arc<str>>,
    /// 语言。
    pub language: Option<Arc<str>>,
    /// WebVTT 注音。
    pub ruby: Option<Arc<str>>,
}

/// 运动区间，时间相对本条字幕的开始。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleMotion {
    /// 开始。
    pub start: MediaTime,
    /// 结束。
    pub end: MediaTime,
    /// 终点。
    pub to: [f32; 2],
}

/// ASS 样式插值。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleTransform {
    /// 开始。
    pub start: MediaTime,
    /// 结束。
    pub end: MediaTime,
    /// 插值曲线的指数。
    pub acceleration: f32,
    /// 变化的字段及其目标值。
    pub target: SubtitleStyle,
}

/// 卡拉 OK 的时间和高亮方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Karaoke {
    /// 开始高亮。
    pub start: MediaTime,
    /// 高亮结束。
    pub end: MediaTime,
    /// 高亮方式。
    pub mode: KaraokeMode,
}

/// 音节切换方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KaraokeMode {
    /// 音节开始时换色。
    Step,
    /// 逐字扫过音节。
    Sweep,
    /// 音节开始前不显示描边。
    Outline,
}
