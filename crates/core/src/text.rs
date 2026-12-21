//! 文字：核心排版（字体回退、整形、断行、双向文本），Skrifa 读字形、aureole-raster 栅格化（见 `rasterize.rs`），
//! 字形放进图集，生成字形图元。
//!
//! 排版用逻辑像素；栅格化用物理像素（字号 × 窗口缩放）。没有缩放旋转时，
//! 字形对齐到物理像素，水平方向保留 4 档亚像素位置，既清晰又不会字距忽大忽小。

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use fontique::{Collection, FallbackKey, Script};
use crate::typeset::{
    Affinity, Alignment, BoundingBox, Cluster, Cursor, FontContext, FontData, Layout, LayoutContext,
    PositionedLayoutItem, RangedBuilder, Selection, Style,
};
use scene::{AtlasKind, AtlasUpdate, Color, GlyphAtlas, Quad};
use aureole_inline::InlineStr;

use crate::font;
use crate::geometry::Affine;
use crate::geometry::Rect;
use crate::vector::{PathCache, Raster};
use rasterize::{GlyphRequest, Rasterizer};

mod inline;
mod commands;
use commands::LabelGlyphs;
mod rasterize;

mod block;
#[cfg(feature = "char-grid")]
mod cells;
mod glyphs;
mod rich;
mod selection;

#[cfg(feature = "char-grid")]
pub(crate) use cells::*;
pub(crate) use rich::*;
pub(crate) use selection::*;

pub use inline::InlineAlign;
pub(crate) use inline::{InlineMetrics, InlineSlot, PLACEHOLDER};

/// 截断时加在末尾的省略号
const ELLIPSIS: &str = "…";
/// 水平亚像素档数
const SUBPIXEL_BINS: f32 = 4.0;

/// 字形的颜色和透明度（透明度对彩色字形也生效）
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Ink {
    pub color: Color,
    pub opacity: f32,
    /// 渐变填充（显示列表里的下标，0 表示用 `color`），彩色字形不用
    pub gradient: u32,
}

/// 文字在行内的水平对齐。对齐的范围是文字元素的内容区：要居中一行字，元素本身要比字宽
/// （设宽度、`full_width`，或者在纵向容器里默认拉伸）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TextAlign {
    /// 行首（从左到右的文字是左边）
    #[default]
    Start,
    /// 居中
    Center,
    /// 行尾
    End,
    /// 两端对齐：拉开词间（中文是字间）的距离让每行排满，段落最后一行靠行首
    Justify,
}

/// 影响排版的样式。颜色不在这里：改颜色不需要重新排版
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextStyle {
    pub size: f32,
    pub weight: f32,
    /// 字号的倍数
    pub line_height: f32,
    pub underline: bool,
    pub strikethrough: bool,
    /// 字体族的编号（见 [`font::family_id`]），0 是系统界面字体
    pub family: u32,
    pub italic: bool,
    /// 字距，逻辑像素
    pub letter_spacing: f32,
    pub align: TextAlign,
    /// 等宽数字（OpenType 的 tnum 特性）
    pub tabular: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            size: 14.0,
            weight: 400.0,
            line_height: 1.4,
            underline: false,
            strikethrough: false,
            family: 0,
            italic: false,
            letter_spacing: 0.0,
            align: TextAlign::Start,
            tabular: false,
        }
    }
}

/// `font_family` 的值里的字体族名：一个，或者逗号隔开的几个（前面的优先）。名字两边可以有空格、引号
pub(crate) fn family_names(names: &str) -> impl Iterator<Item = &str> {
    names.split(',').map(|name| name.trim().trim_matches(['"', '\''])).filter(|name| !name.is_empty())
}

/// 符号的回退字体，排在系统给的回退字体后面（系统里有哪个用哪个）。
/// 系统的回退按文字种类找，问的是这种文字的样例，几何图形、箭头、技术符号、装饰符号这些问不到，所以自己列
#[cfg(any(target_os = "macos", target_os = "ios"))]
const SYMBOL_FAMILIES: &[&str] = &["Menlo", "Apple Symbols", "STIX Two Math", "Hiragino Sans", "Zapf Dingbats", "Apple Braille"];
#[cfg(target_os = "windows")]
const SYMBOL_FAMILIES: &[&str] = &["Consolas", "Segoe UI Symbol", "Cambria Math", "MS Gothic"];
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
const SYMBOL_FAMILIES: &[&str] = &["DejaVu Sans Mono", "DejaVu Sans", "Noto Sans Symbols", "Noto Sans Symbols2", "Noto Sans Symbols 2", "Noto Sans Math", "FreeSerif", "Symbola"];

/// 把符号的回退字体接到汉字这一项后面：每个字体请求都查询这一项，
/// 排在指定的字体、这段文字自己的回退、系统给汉字的回退后面，所以只有原来缺字的字才会用到它们
fn add_symbol_fallbacks(collection: &mut Collection) {
    let han = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
    // 先向系统要：这一项有了内容就不再问系统，直接追加会把系统给的盖掉
    let _ = collection.fallback_families(han).count();
    let symbols: Vec<_> = SYMBOL_FAMILIES.iter().filter_map(|name| collection.family_id(name)).collect();
    collection.append_fallbacks(han, symbols.into_iter());
}

/// 排版里每段文字带的刷子：富文本里的第几段（从 1 起），0 是没有单独样式的部分（普通文字全是 0）。
/// 颜色、链接的悬停这些只影响绘制的东西按它查，改了不用重新排版
pub(crate) type SpanId = u32;

/// 富文本里一段文字自己的排版样式，没设的跟着整段
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SpanStyle {
    pub size: Option<f32>,
    pub weight: Option<f32>,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    /// 行内代码：等宽字体、小一点的字号、淡淡的底色
    pub code: bool,
    /// 字体族的编号（见 [`font::family_id`]）
    pub family: Option<u32>,
    pub letter_spacing: Option<f32>,
}

/// 链接被点击时做什么：有处理器调用处理器，否则打开网址
#[derive(Clone)]
pub(crate) struct Link {
    pub url: Option<String>,
    pub on_click: Option<Rc<dyn Fn(())>>,
}

/// 富文本的一段
#[derive(Clone)]
pub(crate) struct RichSpan {
    pub text: String,
    pub style: SpanStyle,
    /// 自己的颜色，改了只重画；`None` 跟着整段（链接用默认的强调色）
    pub color: Option<Color>,
    pub link: Option<Link>,
}

/// 富文本：各段的文字、样式、颜色和链接。普通文字没有这一份，不多占内存、不多花时间
pub(crate) struct Rich {
    pub spans: Vec<RichSpan>,
    /// 每段在全文里的字节范围
    ranges: Vec<Range<usize>>,
    /// 链接是第几段（按出现的顺序）
    links: Vec<usize>,
    /// 指针下、按着、有键盘焦点的链接（链接的序号）
    pub hovered: Option<usize>,
    pub pressed: Option<usize>,
    pub focused: Option<usize>,
    /// 行内元素（见 `text/inline.rs`）；没有时什么都不多做
    inlines: inline::Inlines,
}

/// 链接的颜色（默认的，见 `theme.rs`）：平时、悬停、按下
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LinkColors {
    pub normal: Color,
    pub hover: Color,
    pub pressed: Color,
}

/// 绘制时一段文字的颜色和要不要加下划线（悬停的链接）
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct SpanInk {
    pub color: Option<Color>,
    pub underline: bool,
    /// 画的时候字往下挪多少（负数往上）：行内代码的字比正文小、和正文共用基线，往上提到和正文上下居中
    pub dy: f32,
}

/// 文字绕排时旁边一个元素占掉的地方（相对文字原点）：上边从 `top` 到 `bottom` 之间的行，左边让出 `left`、右边让出 `right`
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Around {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

/// 量过一次的结果：按哪个最大宽度量的、量出来的大小、第一行和最后一行的基线
#[derive(Clone, Copy)]
struct Measured {
    width: Option<f32>,
    size: [f32; 2],
    baselines: Option<(f32, f32)>,
}

/// 按 `max_lines` 截断后显示的文字和它的排版
struct Truncated {
    text: String,
    layout: Layout,
}

/// 算好的选区矩形和算的时候选区的两端。绘制每帧都要这些矩形：一个选择根选中一万段时，每帧问一万次排版
struct SelectionBoxes {
    anchor: Cursor,
    focus: Cursor,
    boxes: Vec<BoundingBox>,
}

// 普通独有排版仍内联在元素中。只有命中重复标签才分配共享指针。
// 需要独立断行或编辑行内元素时，绝不修改其他节点正在使用的行坐标。
#[allow(clippy::large_enum_variant)]
enum BlockLayout {
    Local(Layout),
    Shared(Rc<Layout>),
}
impl std::ops::Deref for BlockLayout {
    type Target = Layout;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Local(l) => l,
            Self::Shared(l) => l,
        }
    }
}
impl std::ops::DerefMut for BlockLayout {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Local(l) => l,
            Self::Shared(l) => Rc::make_mut(l),
        }
    }
}

/// 文字元素的内容
#[derive(Default)]
pub(crate) struct TextBlock {
    content: InlineStr,
    style: TextStyle,
    /// 最多显示几行，0 表示不限。超出时最后一行截断，末尾加省略号
    max_lines: usize,
    layout: Option<BlockLayout>,
    /// 上次断行用的最大宽度；`None` 表示还没断过
    broken_at: Option<Option<f32>>,
    /// 断行后行数超过 `max_lines` 时截断的结果
    truncated: Option<Box<Truncated>>,
    /// 能用指针选中、复制（[`crate::Element::selectable`]）
    pub selectable: bool,
    /// 选区，在显示出来的排版上（截断时是截断后的文字）
    selection: Option<Selection>,
    /// 上次算的选区矩形：选区的两端没变、排版没变时直接用。放在堆上，没选中的文字只占一个指针
    selection_boxes: Option<Box<SelectionBoxes>>,
    /// 用 Command+A 全选：复制原文（截断时也是完整的）
    selected_all: bool,
    /// 双击选中的词：之后拖动时按词扩展
    word: Option<Range<usize>>,
    /// 富文本的各段（[`crate::rich_text`]）；普通文字是 `None`
    rich: Option<Box<Rich>>,
    pub selection_color: Color,
    /// 绕排：旁边的元素占掉的地方（[`crate::flow`]）
    around: Vec<Around>,
    /// 绕排容器里最后一段文字：高度至少到旁边的元素底下，把容器撑高
    clear: f32,
    /// 在选择根（[`crate::Element::selection_root`]）里：选择根的节点键。由元素树在选择时写，绘制时判断选区是不是有焦点
    pub selection_root: Option<u64>,
    /// 上次生成的字形图元：排版变了（重新断行、对齐）时清掉，别的元素变了、这段文字没动时照样用
    glyphs: LabelGlyphs,
    /// 最近几次量的结果（轮着放）。布局求一行、一列的大小时会按最大内容、最小内容、确定的宽度把同一段文字
    /// 轮着量好几遍（改一个标签的内容要量九次），每换一次宽度都要重新断行；内容、样式、绕排、行数变了时清掉
    measured: [Option<Measured>; 3],
    /// 下一个量的结果放在哪一格
    measured_next: u8,
    /// 最近一次量的结果的基线（布局量完马上读）
    measured_baselines: Option<Option<(f32, f32)>>,
}

impl TextBlock {
    pub fn with_content(content: String) -> Self {
        Self { content: content.into(), ..Default::default() }
    }

    /// 继承之后的样式
    pub fn style(&self) -> &TextStyle {
        &self.style
    }

    /// 内容或样式变了才返回 true（需要重新排版）。内容变了时选区清空
    pub fn update(&mut self, f: impl FnOnce(&mut InlineStr, &mut TextStyle)) -> bool {
        let (content, style) = (self.content.clone(), self.style);
        f(&mut self.content, &mut self.style);
        let changed = self.content != content || self.style != style;
        if changed {
            if self.content != content {
                self.clear_selection();
            }
            self.invalidate();
        }
        changed
    }

    /// 内容（没截断的原文）；行内元素不算（它在全文里的占位字符不出现在这里）
    pub fn content(&self) -> &str {
        self.rich.as_deref().and_then(Rich::plain).unwrap_or(&self.content)
    }

    /// 丢掉排版（加载了新字体），下次用到时重新排
    pub fn invalidate(&mut self) {
        self.layout = None;
        self.broken_at = None;
        self.truncated = None;
        self.forget_measures();
    }

    /// 断行的条件变了：量过的结果不能再用
    fn forget_measures(&mut self) {
        self.measured = [None; 3];
        self.measured_baselines = None;
    }

    /// 绕排的区域和最低高度，变了返回 true（需要重新布局）
    pub fn set_around(&mut self, around: Vec<Around>, clear: f32) -> bool {
        if self.around == around && self.clear == clear {
            return false;
        }
        self.around = around;
        self.clear = clear;
        self.broken_at = None;
        self.truncated = None;
        self.forget_measures();
        true
    }

    /// 一行大约多高（逐行断行时先按它估）
    fn line_guess(&self) -> f32 {
        self.style.size * self.style.line_height
    }

    /// 最多显示几行，0 是不限
    pub fn max_lines(&self) -> usize {
        self.max_lines
    }

    /// 改最多显示的行数，变了返回 true（需要重新布局）
    pub fn set_max_lines(&mut self, lines: usize) -> bool {
        if self.max_lines == lines {
            return false;
        }
        self.max_lines = lines;
        self.broken_at = None;
        self.truncated = None;
        self.selection = None;
        self.forget_measures();
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GlyphKey {
    font: u64,
    index: u32,
    glyph: u32,
    /// 物理像素字号的位模式
    size: u32,
    subpixel: u8,
    coords: u64,
    embolden: bool,
    /// 合成斜体的倾斜角度（度），0 表示不倾斜
    skew: i8,
}

/// 拼成四个整数再哈希（每个字段单独写一次的话，绘制时每个字形都多几次哈希调用）
impl Hash for GlyphKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.font);
        state.write_u64((self.index as u64) << 32 | self.glyph as u64);
        let synthesis = (self.embolden as u64) << 8 | self.skew as u8 as u64;
        state.write_u64((self.size as u64) << 32 | (self.subpixel as u64) << 16 | synthesis);
        state.write_u64(self.coords);
    }
}

/// 字形缓存的哈希：键是几个整数，乘法混合就够了。绘制时每个字形查一次缓存，
/// 默认的 SipHash 在这里占了绘制文字的三分之一
#[derive(Default)]
pub(crate) struct GlyphHasher(u64);

impl Hasher for GlyphHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(byte as u64);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    /// 字符网格按字查字形时的键
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
}

/// 每个实例只算一次图集用的轴坐标摘要，绘制时直接借用同一实例。
pub(crate) fn hash_coords(coords: &[read_fonts::model::NormalizedCoord]) -> u64 {
    if coords.is_empty() {
        return 0;
    }
    let mut hasher = DefaultHasher::new();
    coords.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy)]
struct GlyphEntry {
    kind: AtlasKind,
    uv: [f32; 4],
    left: i32,
    top: i32,
    width: u32,
    height: u32,
}

/// 一段排版上次生成的字形图元（每个文字元素一份，输入框每段一份）。排版没变、生成的条件（原点、变换、颜色、
/// 缩放、图集）也没变时原样拷贝，不再逐个字形查缓存、算位置。排版变了由持有它的一方清掉（[`GlyphQuads::clear`]）
#[derive(Default)]
pub(crate) struct GlyphQuads {
    /// 生成时的条件；`None` 表示没有能用的图元
    stamp: Option<GlyphStamp>,
    /// 生成时富文本各段的颜色（普通文字是空的）
    spans: Vec<SpanInk>,
    quads: Vec<Quad>,
}

/// 生成字形图元时的条件：一样时生成的图元也一样
#[derive(Clone, Copy, PartialEq)]
struct GlyphStamp {
    origin: [f32; 2],
    world: Affine,
    ink: Ink,
    scale: f32,
    /// 图集扩大过几次（扩大后字形在图集里的位置都变了）
    atlas: u64,
    /// 测试丢掉过几次留着的图元（[`TextSystem::forget_glyphs`]）
    forgotten: u64,
}

impl GlyphQuads {
    /// 排版变了：下次重新生成（留着内存，重新生成时不用再分配）
    pub fn clear(&mut self) {
        self.stamp = None;
    }

    /// 不再画了（滚出去的段）：连内存一起还掉
    pub fn release(&mut self) {
        *self = Self::default();
    }
}

// 每个窗口独立保留近期的短标签排版。选区和绘制缓存仍归各自的节点所有。
struct Label {
    last: u64,
    content: InlineStr,
    style: TextStyle,
    layout: Rc<Layout>,
    measured: Measured,
}
#[derive(Default)]
struct LabelCache {
    frame: u64,
    // 只保留最近的候选，不用指纹低位选槽，避免两个交替出现的标签互相驱逐。
    seen: [u64; 16],
    cursor: usize,
    entries: Vec<Label>,
}
impl LabelCache {
    const CAPACITY: usize = 16;
    const LIFETIME: u64 = 32;

    fn next_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        if self.frame.is_multiple_of(Self::LIFETIME) {
            self.entries
                .retain(|e| self.frame.wrapping_sub(e.last) < Self::LIFETIME);
            self.seen.fill(0);
            self.cursor = 0;
        }
    }

    fn find(
        &mut self,
        content: &str,
        style: &TextStyle,
        width: Option<f32>,
    ) -> Option<(Rc<Layout>, Measured, bool)> {
        let entry = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.measured.width == width && e.content == content && e.style == *style)?;
        let previous = entry.last != self.frame;
        entry.last = self.frame;
        Some((entry.layout.clone(), entry.measured, previous))
    }

    fn insert(&mut self, item: Label) {
        // 连续缩放只留同一标签的两个历史宽度，以免挤掉其他热项。
        let mut variants = 0;
        let mut victim = None;
        let mut age = 0;
        for (i, e) in self.entries.iter().enumerate() {
            if e.content == item.content && e.style == item.style {
                variants += 1;
                let elapsed = self.frame.wrapping_sub(e.last);
                if elapsed > age {
                    victim = Some(i);
                    age = elapsed;
                }
            }
        }
        if variants >= 2
            && let Some(i) = victim
        {
            self.entries[i] = item;
        } else if self.entries.len() < Self::CAPACITY {
            self.entries.push(item);
        } else if let Some((i, _)) = self
            .entries
            .iter()
            .enumerate()
            .max_by_key(|(_, e)| self.frame.wrapping_sub(e.last))
        {
            self.entries[i] = item;
        }
    }
    fn shaped(&self, content: &str, style: &TextStyle) -> Option<&Layout> {
        self.entries
            .iter()
            .find(|e| e.content == content && e.style == *style)
            .map(|e| e.layout.as_ref())
    }
    fn admit(&mut self, content: &str, shared: bool) -> bool {
        if self.entries.len() >= Self::CAPACITY && self.entries.iter().all(|e| e.last == self.frame)
        {
            return false;
        }
        if !shared {
            let mut hash = DefaultHasher::new();
            hash.write(content.as_bytes());
            let fingerprint = hash.finish();
            if !self.seen.contains(&fingerprint) {
                self.seen[self.cursor] = fingerprint;
                self.cursor = (self.cursor + 1) % self.seen.len();
                return false;
            }
        }
        if self.entries.is_empty() {
            self.entries.reserve_exact(Self::CAPACITY);
        }
        true
    }
}

/// 字体库、排版缓冲、栅格化器、字形图集和字形缓存，每棵元素树一份
pub(crate) struct TextSystem {
    labels: LabelCache,
    pub(crate) label_hits: usize,
    pub(crate) cross_frame_hits: usize,
    fonts: Option<FontContext>,
    layouts: LayoutContext,
    rasterizer: Rasterizer,
    atlas: GlyphAtlas,
    /// `None` 表示空字形（例如空格）
    glyphs: HashMap<GlyphKey, Option<GlyphEntry>, BuildHasherDefault<GlyphHasher>>,
    /// 路径的栅格化缓存（路径和字形共用图集，各占一页）
    paths: PathCache,
    /// 本次绘制中图集放不下的种类
    full: Option<AtlasKind>,
    /// 窗口缩放（逻辑像素 -> 物理像素），决定栅格化的分辨率
    scale: f32,
    /// 已经登记进字体库的自定义字体份数（见 [`fonts`]）
    fonts_loaded: usize,
    /// 由应用提供的字体按原始轮廓绘制，不套用系统字体的平滑补偿。
    #[cfg(target_os = "macos")]
    custom_fonts: std::collections::HashSet<u64>,
    /// 字形图集扩大过几次（扩大后字形的位置都变了，字符网格缓存的图元要重新生成）
    atlas_generation: u64,
    /// 测试丢掉过几次文字、输入框留着的字形图元（[`Self::forget_glyphs`]）
    forgotten: u64,
    /// 文字、输入框累计重新生成过多少个图元（不算拷贝留着的；测试和基准用）
    pub generated: usize,
    pub(crate) translated_glyphs: usize,
    pub(crate) text_patches: usize,
    pub(crate) stable_text: Vec<Range<u32>>,
    replacement: Option<commands::Replacement>,
}

/// 没有系统事件循环的线程也会扫描字体（测试、后台预热）。Apple 平台枚举字体产生的
/// 临时对象应在扫描结束时释放，不能依赖窗口事件循环或等线程退出才回收。
fn scan_system_fonts() -> FontContext {
    #[cfg(target_vendor = "apple")]
    {
        objc2::rc::autoreleasepool(|_| FontContext::new())
    }
    #[cfg(not(target_vendor = "apple"))]
    FontContext::new()
}

/// 在后台扫好的系统字体列表，第一个建文字系统的拿走（见 [`prepare_system_fonts`]）
static PREPARED_FONTS: std::sync::Mutex<Option<std::thread::JoinHandle<FontContext>>> = std::sync::Mutex::new(None);

/// 在后台线程上先扫一遍系统字体，第一个窗口建文字系统时直接拿来用，不在主线程上扫。
/// 宿主一启动就调用：这时还在建事件循环（几十毫秒），扫完了窗口才建好。没调用过时文字系统照旧当场扫，结果一样
pub fn prepare_system_fonts() {
    let mut prepared = PREPARED_FONTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if prepared.is_none() {
        *prepared = std::thread::Builder::new().name("aureole-fonts".into()).spawn(scan_system_fonts).ok();
    }
}

/// 优先接收后台预热的字体列表。macOS 注册表发生变化时重新获取系统目录。
fn system_fonts() -> FontContext {
    let prepared = PREPARED_FONTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let fonts = prepared.and_then(|scan| scan.join().ok());
    #[cfg(target_os = "macos")]
    let fonts = fonts.filter(FontContext::is_current);
    fonts.unwrap_or_else(scan_system_fonts)
}

impl TextSystem {
    pub fn new() -> Self {
        Self {
            labels: LabelCache::default(),
            label_hits: 0,
            cross_frame_hits: 0,
            fonts: None,
            layouts: LayoutContext::new(),
            rasterizer: Rasterizer::new(),
            atlas: GlyphAtlas::new(),
            glyphs: HashMap::default(),
            paths: PathCache::default(),
            full: None,
            scale: 1.0,
            fonts_loaded: font::count(),
            #[cfg(target_os = "macos")]
            custom_fonts: Default::default(),
            atlas_generation: 0,
            forgotten: 0,
            generated: 0,
            translated_glyphs: 0,
            text_patches: 0,
            stable_text: Vec::new(),
            replacement: None,
        }
    }

    pub(crate) fn fonts_ready(&self) -> bool {
        self.fonts.is_some()
    }

    /// 首个文字元素挂载时再接收后台预热结果。画布和编辑器可以直接从 builder 进入。
    pub(crate) fn ensure_fonts(&mut self) {
        if self.fonts.is_none() {
            let mut fonts = system_fonts();
            add_symbol_fallbacks(&mut fonts.collection);
            // 首次建库没有旧排版需要失效，保留正在准入的首个短标签。
            let added = font::loaded_since(0);
            self.fonts_loaded = added.len();
            for blob in added {
                #[cfg(target_os = "macos")]
                self.custom_fonts.insert(blob.id());
                fonts.collection.register_fonts(blob, None);
            }
            self.fonts = Some(fonts);
        }
    }

    fn builder(&mut self, style: TextStyle, round: bool) -> RangedBuilder<'_> {
        self.ensure_fonts();
        self.layouts.builder(self.fonts.as_mut().expect("已初始化字体库"), style, round)
    }

    /// 已经同步到这个文字系统的字体版本。字体只追加，不覆盖已有的登记。
    pub(crate) fn font_revision(&self) -> usize {
        self.fonts_loaded
    }

    /// 把之后加载的自定义字体登记进自己的字体库，有新字体时返回 true（已经排好的文字要重新排）
    pub fn sync_fonts(&mut self) -> bool {
        if font::count() == self.fonts_loaded {
            return false;
        }
        if self.fonts.is_none() {
            // 无文字的窗口只跟踪版本。真正建库时从第一份字体开始登记。
            self.fonts_loaded = font::count();
            return true;
        }
        let added = font::loaded_since(self.fonts_loaded);
        self.clear_labels();
        self.layouts.reset_fonts();
        self.fonts_loaded += added.len();
        for blob in added {
            #[cfg(target_os = "macos")]
            self.custom_fonts.insert(blob.id());
            self.fonts.as_mut().expect("已初始化字体库").collection.register_fonts(blob, None);
        }
        true
    }

    /// 窗口缩放（逻辑像素 -> 物理像素）
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// 返回是否变了；字形缓存按物理字号区分，不用清
    pub fn set_scale(&mut self, scale: f32) -> bool {
        let changed = self.scale != scale;
        self.scale = scale;
        changed
    }

    pub(crate) fn finish_labels(&mut self) {
        self.labels.next_frame();
    }

    pub(crate) fn clear_labels(&mut self) {
        self.labels.seen.fill(0);
        self.labels.cursor = 0;
        self.labels.entries.clear();
    }

    pub(crate) fn build(&mut self, content: &str, style: &TextStyle) -> Layout {
        let mut builder = self.builder(*style, false);
        builder.build(content)
    }

    /// 编辑器的一段：排进已有的排版里（复用它的内存），行高、行顶取整到像素
    pub(crate) fn build_into(&mut self, layout: &mut Layout, content: &str, style: &TextStyle) {
        let mut builder = self.builder(*style, true);
        builder.build_into(layout, content);
    }

    /// 图集某一页的边长和用量
    pub fn atlas_usage(&self, kind: scene::AtlasKind) -> (u32, f32) {
        self.atlas.usage(kind)
    }

    pub fn take_atlas_updates(&mut self) -> Vec<AtlasUpdate> {
        self.atlas.take_updates()
    }

    pub fn atlas_snapshot(&self) -> Vec<AtlasUpdate> {
        self.atlas.snapshot()
    }

    /// 局部更新时图集放不下：交回完整的绘制流程扩容、重新生成所有引用。
    pub(crate) fn atlas_full(&self) -> bool {
        self.full.is_some()
    }

    /// 本次绘制中图集满了：扩大图集（最大时清空），丢掉这一种的缓存。没满时返回 `None`；满了要重画，
    /// 返回 `Some(这一页还能不能再扩大)`：已经是最大的一页时重画一遍就够了，再满重来也放不下
    pub fn grow_if_full(&mut self) -> Option<bool> {
        let kind = self.full.take()?;
        self.atlas.grow(kind);
        self.atlas_generation += 1;
        match kind {
            AtlasKind::Path => self.paths.clear(),
            _ => self.glyphs.retain(|_, entry| entry.is_none_or(|e| e.kind != kind)),
        }
        Some(self.atlas.usage(kind).0 < scene::max_atlas_size())
    }

    /// 路径变形的配对（缓存）
    pub fn morph_pair(&mut self, from: &crate::vector::VectorPath, to: &crate::vector::VectorPath) -> std::sync::Arc<crate::morph::MorphPair> {
        self.paths.pair(from, to)
    }

    /// 变形结束，图集里预留的那块还回去
    pub fn release_slot(&mut self, slot: Option<crate::vector::Slot>) {
        self.paths.release(slot);
    }

    /// 字形图集扩大过几次
    #[cfg(feature = "char-grid")]
    pub fn atlas_generation(&self) -> u64 {
        self.atlas_generation
    }

    /// 文字、输入框留着的字形图元都不再用，下次绘制整段重新生成（测试拿它对照复用的结果）
    pub fn forget_glyphs(&mut self) {
        self.forgotten += 1;
    }

    /// 借出栅格化路径要用的东西
    pub fn raster(&mut self) -> Raster<'_> {
        Raster { scale: self.scale, atlas: &mut self.atlas, cache: &mut self.paths, full: &mut self.full }
    }
}
