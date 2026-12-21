use std::borrow::{Borrow, Cow};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

const LIMIT: usize = 23;

/// 按键和文字标签共用的不可变 UTF-8 文本。
/// 最多 23 字节直接存放，较长的文本可跨事件和标签共享。
#[derive(Clone)]
pub struct InlineStr(Repr);

#[derive(Clone)]
enum Repr {
    Short { len: u8, bytes: [u8; LIMIT - 1] },
    Full([u8; LIMIT]),
    Static(&'static str),
    Shared(Arc<str>),
}

impl InlineStr {
    /// 复制短文本，长文本申请一次共享存储。
    #[inline]
    pub fn new(value: impl AsRef<str>) -> Self {
        let s = value.as_ref();
        if s.len() <= LIMIT {
            Self::new_inline(s)
        } else {
            Self(Repr::Shared(Arc::from(s)))
        }
    }

    /// 保存静态字符串，无需分配。
    pub const fn new_static(s: &'static str) -> Self {
        Self(Repr::Static(s))
    }

    /// 将短字符串保存在内部。超过 23 字节时会 panic。
    pub const fn new_inline(s: &str) -> Self {
        let src = s.as_bytes();
        assert!(src.len() <= LIMIT, "文本超过内联长度");
        if src.len() == LIMIT {
            let mut bytes = [0; LIMIT];
            bytes.copy_from_slice(src);
            Self(Repr::Full(bytes))
        } else {
            let mut bytes = [0; LIMIT - 1];
            let mut i = 0;
            while i < src.len() {
                bytes[i] = src[i];
                i += 1;
            }
            Self(Repr::Short {
                len: src.len() as u8,
                bytes,
            })
        }
    }

    /// 格式化键位名称。短名称直接写入栈上缓冲，不创建临时 String。
    pub fn from_fmt(args: fmt::Arguments<'_>) -> Self {
        if let Some(s) = args.as_str() {
            return Self::new(s);
        }
        let mut out = Writer::default();
        fmt::write(&mut out, args).expect("键名格式化失败");
        out.finish()
    }

    /// 借用原始 UTF-8 文本。
    #[inline]
    pub fn as_str(&self) -> &str {
        let bytes = match &self.0 {
            Repr::Short { len, bytes } => &bytes[..*len as usize],
            Repr::Full(bytes) => &bytes[..],
            Repr::Static(s) => return s,
            Repr::Shared(s) => return s,
        };
        // SAFETY: 两种内联形式只能由 new_inline 从完整的 str 构造，之后字节和长度均不可变。
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    /// 是否使用共享的堆存储。
    pub const fn is_heap_allocated(&self) -> bool {
        matches!(self.0, Repr::Shared(_))
    }
}

#[derive(Default)]
struct Writer {
    bytes: [u8; LIMIT],
    len: usize,
    long: Option<String>,
}
impl Writer {
    fn finish(self) -> InlineStr {
        match self.long {
            Some(s) => InlineStr::from(s),
            None => InlineStr::new_inline(self.prefix()),
        }
    }

    fn prefix(&self) -> &str {
        // SAFETY: write_str 只按完整的 UTF-8 片段追加，前 len 个字节始终有效。
        unsafe { std::str::from_utf8_unchecked(&self.bytes[..self.len]) }
    }
}
impl fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if let Some(long) = &mut self.long {
            long.push_str(s);
        } else if s.len() <= LIMIT - self.len {
            self.bytes[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
            self.len += s.len();
        } else {
            let mut long = String::with_capacity(self.len + s.len());
            long.push_str(self.prefix());
            long.push_str(s);
            self.long = Some(long);
        }
        Ok(())
    }
}

impl Default for InlineStr {
    fn default() -> Self {
        Self::new_inline("")
    }
}
impl Deref for InlineStr {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl AsRef<str> for InlineStr {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl Borrow<str> for InlineStr {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}
impl fmt::Display for InlineStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}
impl fmt::Debug for InlineStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}
impl Hash for InlineStr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state)
    }
}
impl PartialEq for InlineStr {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}
impl Eq for InlineStr {}
impl Ord for InlineStr {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}
impl PartialOrd for InlineStr {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
macro_rules! compare {
    ($($s:ty),*) => {$(
        impl PartialEq<$s> for InlineStr {
            fn eq(&self, other: &$s) -> bool {
                self.as_str() == <$s as AsRef<str>>::as_ref(other)
            }
        }
        impl PartialEq<InlineStr> for $s {
            fn eq(&self, other: &InlineStr) -> bool {
                other == self
            }
        }
    )*};
}
compare!(str, &str, String, &String);

impl From<&str> for InlineStr {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}
impl From<&mut str> for InlineStr {
    fn from(s: &mut str) -> Self {
        Self::new(s)
    }
}
impl From<&String> for InlineStr {
    fn from(s: &String) -> Self {
        Self::new(s)
    }
}
impl From<String> for InlineStr {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}
impl From<Box<str>> for InlineStr {
    fn from(s: Box<str>) -> Self {
        Self::new(s)
    }
}
impl From<Cow<'_, str>> for InlineStr {
    fn from(s: Cow<'_, str>) -> Self {
        Self::new(s)
    }
}
impl From<Arc<str>> for InlineStr {
    fn from(s: Arc<str>) -> Self {
        if s.len() <= LIMIT {
            Self::new_inline(&s)
        } else {
            Self(Repr::Shared(s))
        }
    }
}
impl From<char> for InlineStr {
    fn from(c: char) -> Self {
        Self::new_inline(c.encode_utf8(&mut [0; 4]))
    }
}
impl From<InlineStr> for String {
    fn from(s: InlineStr) -> Self {
        s.as_str().to_owned()
    }
}
impl From<InlineStr> for Arc<str> {
    fn from(s: InlineStr) -> Self {
        match s.0 {
            Repr::Shared(value) => value,
            _ => Self::from(s.as_str()),
        }
    }
}
impl std::str::FromStr for InlineStr {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::new(s))
    }
}

fn collect_parts(parts: impl IntoIterator<Item = impl AsRef<str>>) -> InlineStr {
    let mut writer = Writer::default();
    for part in parts {
        fmt::Write::write_str(&mut writer, part.as_ref()).unwrap();
    }
    writer.finish()
}

impl FromIterator<String> for InlineStr {
    fn from_iter<I: IntoIterator<Item = String>>(items: I) -> Self {
        collect_parts(items)
    }
}

impl<'a> FromIterator<&'a str> for InlineStr {
    fn from_iter<I: IntoIterator<Item = &'a str>>(items: I) -> Self {
        collect_parts(items)
    }
}

impl<'a> FromIterator<&'a String> for InlineStr {
    fn from_iter<I: IntoIterator<Item = &'a String>>(items: I) -> Self {
        collect_parts(items)
    }
}

impl FromIterator<char> for InlineStr {
    fn from_iter<I: IntoIterator<Item = char>>(items: I) -> Self {
        let mut writer = Writer::default();
        for c in items {
            fmt::Write::write_char(&mut writer, c).unwrap();
        }
        writer.finish()
    }
}
