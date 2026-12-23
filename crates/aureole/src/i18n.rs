//! 应用级文案、复数与区域格式。每个实例属于创建它的响应式作用域。
//!
//! ```
//! use aureole::i18n::Localizer;
//! let ui = Localizer::new("en", &[("en", "save = Save"), ("fr", "save = Enregistrer")]).unwrap();
//! ui.set_locale("fr-CA").unwrap();
//! assert_eq!(ui.text("save"), "Enregistrer");
//! ```

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use aureole_core::{Date, ReadingDirection, Signal, StoredValue, Time, signal, stored_value};
use fluent_bundle::{FluentArgs, FluentBundle, FluentResource, FluentValue};
use fluent_syntax::ast::Entry;
use icu_datetime::{DateTimeFormatter, fieldsets};
use icu_decimal::{DecimalFormatter, input::Decimal};
use icu_experimental::dimension::currency::{CurrencyType, formatter::CurrencyFormatter};
use icu_locale::{Locale, LocaleDirectionality};

/// 消息参数。数字保持数值类型，按消息所属语言的复数规则选择分支。
#[derive(Clone, Copy, Debug)]
pub enum Argument<'a> {
    /// 文本参数。
    Text(&'a str),
    /// 数值参数。
    Number(f64),
}

/// 文案加载、查找或格式化失败，包含出错的标识。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocaleError(String);

impl std::fmt::Display for LocaleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LocaleError {}

struct Catalog {
    bundle: FluentBundle<FluentResource>,
    keys: BTreeSet<String>,
}

fn parse(tag: &str) -> Result<Locale, LocaleError> {
    tag.parse().map_err(|_| LocaleError(format!("无法解析语言标识 {tag:?}")))
}

impl Catalog {
    fn parse(tag: &str, source: &str) -> Result<Self, LocaleError> {
        let resource = FluentResource::try_new(source.to_owned())
            .map_err(|(_, errors)| LocaleError(format!("{tag} 文案语法错误 {errors:?}")))?;
        let keys = resource.entries().filter_map(|entry| match entry {
            Entry::Message(m) if m.value.is_some() => Some(m.id.name.to_owned()),
            _ => None,
        }).collect();
        let id = tag.parse().map_err(|_| LocaleError(format!("文案语言不支持 {tag}")))?;
        let mut bundle = FluentBundle::new(vec![id]);
        // 纯文本界面、窗口标题与断言不自动插入不可见的 U+2068/U+2069 隔离控制符；
        // 需要显式双向隔离的文案可在 .ftl 中直接写入对应码点。
        bundle.set_use_isolating(false);
        bundle.add_resource(resource).map_err(|errors| LocaleError(format!("{tag} 文案冲突 {errors:?}")))?;
        Ok(Self { bundle, keys })
    }
}

/// 每个区域缓存的货币格式化器上限，避免传入大量币种代码时无限增长。
const MAX_CACHED_CURRENCIES: usize = 64;

struct Resources {
    catalogs: BTreeMap<String, Catalog>,
    fallback: String,
}

struct Region {
    locale: Locale,
    chain: Vec<String>,
    direction: ReadingDirection,
    numbers: DecimalFormatter,
    dates: DateTimeFormatter<fieldsets::YMD>,
    times: DateTimeFormatter<fieldsets::T>,
    currencies: RefCell<BTreeMap<CurrencyType, CurrencyFormatter<DecimalFormatter>>>,
}

impl Resources {
    fn region(&self, tag: &str) -> Result<Region, LocaleError> {
        let locale = parse(tag)?;
        let direction = if LocaleDirectionality::new_extended().is_right_to_left(&locale.id) {
            ReadingDirection::Rtl
        } else {
            ReadingDirection::Ltr
        };
        let mut chain = Vec::new();
        let mut consider = |candidate: &str| {
            if self.catalogs.contains_key(candidate) && !chain.iter().any(|tag| tag == candidate) {
                chain.push(candidate.to_owned());
            }
        };
        let id = locale.id.to_string();
        let mut candidate = id.as_str();
        while let Some((parent, _)) = candidate.rsplit_once('-') {
            consider(candidate);
            candidate = parent;
        }
        // 地区没有专属文案时先试该地区的文字系统，如 zh-TW → zh-Hant → zh。
        // 显式指定了脚本时禁止回退到另一种脚本。格式化仍用请求的完整区域。
        if locale.id.script.is_none() && locale.id.region.is_some() {
            let mut expanded = locale.id.clone();
            icu_locale::LocaleExpander::new_extended().maximize(&mut expanded);
            if let Some(script) = expanded.script {
                consider(&format!("{}-{script}", locale.id.language));
            }
        }
        consider(candidate);
        if !chain.contains(&self.fallback) {
            chain.push(self.fallback.clone());
        }
        let numbers = DecimalFormatter::try_new((&locale).into(), Default::default()).map_err(|e| LocaleError(format!("无法加载 {tag} 的区域数据 {e}")))?;
        let dates = DateTimeFormatter::try_new((&locale).into(), fieldsets::YMD::medium())
            .map_err(|e| LocaleError(format!("{tag} 日期格式错误 {e}")))?;
        let times = DateTimeFormatter::try_new((&locale).into(), fieldsets::T::medium())
            .map_err(|e| LocaleError(format!("{tag} 时间格式错误 {e}")))?;
        Ok(Region { locale, chain, direction, numbers, dates, times, currencies: RefCell::new(BTreeMap::new()) })
    }
}

/// 可独立切换语言的应用文案。共享同一个句柄的视图会一起更新，窗口之间不依赖全局变量。
#[derive(Clone, Copy)]
pub struct Localizer {
    resources: StoredValue<Resources>,
    region: Signal<Rc<Region>>,
}

impl Localizer {
    /// 一次解析所有语言。默认语言必须存在，重复语言、重复键和非法语法都会报错。
    pub fn new(fallback: &str, sources: &[(&str, &str)]) -> Result<Self, LocaleError> {
        let fallback = parse(fallback)?.id.to_string();
        let mut catalogs = BTreeMap::new();
        for &(tag, source) in sources {
            let key = parse(tag)?.id.to_string();
            let catalog = Catalog::parse(&key, source)?;
            if catalogs.insert(key.clone(), catalog).is_some() {
                return Err(LocaleError(format!("语言重复 {key}")));
            }
        }
        if !catalogs.contains_key(&fallback) {
            return Err(LocaleError(format!("缺少默认语言 {fallback}")));
        }
        let resources = Resources { catalogs, fallback };
        let region = resources.region(&resources.fallback)?;
        Ok(Self { resources: stored_value(resources), region: signal(Rc::new(region)) })
    }

    /// 当前区域的标准语言标识。可以比实际使用的文案更具体。
    pub fn locale(self) -> String {
        self.region.with(|v| v.locale.to_string())
    }

    /// 原子切换文案、阅读方向和格式化规则。失败时保留原语言。
    pub fn set_locale(self, tag: &str) -> Result<(), LocaleError> {
        let locale = parse(tag)?;
        if !self.region.with_untracked(|r| r.locale == locale) {
            let region = self.resources.with(|res| res.region(tag))?;
            self.region.set(Rc::new(region));
        }
        Ok(())
    }

    /// 采用系统首选语言。系统未提供时保留当前区域，返回 `false`。可在应用启动时或用户选择跟随系统时调用。
    #[cfg(feature = "native")]
    pub fn use_system_locale(self) -> Result<bool, LocaleError> {
        let Some(tag) = crate::preferred_language() else { return Ok(false) };
        self.set_locale(&tag)?;
        Ok(true)
    }

    /// 由语言文字系统决定的阅读方向，适合绑定到根元素的 `reading_direction`。
    pub fn direction(self) -> ReadingDirection {
        self.region.with(|r| r.direction)
    }

    /// 按区域、父语言、默认语言查找。没有可用文案时显示键本身。
    pub fn text(self, key: &str) -> String {
        self.format(key, &[]).unwrap_or_else(|_| key.to_owned())
    }

    /// 格式化带参数的消息（不在插值两端额外插入不可见的双向隔离控制符）。缺少参数、数值非有限或引用不存在时报告错误。
    pub fn format(self, key: &str, args: &[(&str, Argument<'_>)]) -> Result<String, LocaleError> {
        let mut params = FluentArgs::with_capacity(args.len());
        for &(name, value) in args {
            let value: FluentValue<'_> = match value {
                Argument::Text(v) => v.into(),
                Argument::Number(v) if v.is_finite() => v.into(),
                _ => return Err(LocaleError(format!("{key} 的参数 {name} 无效"))),
            };
            params.set(name, value);
        }
        let region = self.region.get();
        self.resources.with(|res| {
            for tag in &region.chain {
                let bundle = &res.catalogs[tag].bundle;
                let Some(msg) = bundle.get_message(key) else { continue };
                let Some(pattern) = msg.value() else { continue };
                let mut errors = Vec::new();
                let output = bundle.format_pattern(pattern, Some(&params), &mut errors);
                return if errors.is_empty() { Ok(output.into_owned()) }
                    else { Err(LocaleError(format!("{tag} 文案 {key} 出错 {errors:?}"))) };
            }
            Err(LocaleError(format!("缺少文案 {key}")))
        })
    }

    /// 直接对照默认文案，按键名列出指定语言缺失的条目（不应用回退）。
    pub fn missing_keys(self, tag: &str) -> Result<Vec<String>, LocaleError> {
        let tag = parse(tag)?.id.to_string();
        self.resources.with(|res| {
            let target = res.catalogs.get(&tag).ok_or_else(|| LocaleError(format!("未加载 {tag}")))?;
            Ok(res.catalogs[&res.fallback].keys.difference(&target.keys).cloned().collect())
        })
    }

    /// 按本地数字和分隔符格式化十进制值。输入使用小数点，保留小数尾零。
    pub fn number(self, value: &str) -> Result<String, LocaleError> {
        let decimal = value.parse::<Decimal>().map_err(|_| LocaleError("不是十进制数".into()))?;
        Ok(self.region.with(|r| r.numbers.format(&decimal).to_string()))
    }

    /// 按区域和三字母货币代码格式化十进制金额，货币规则与符号由区域数据决定。
    pub fn currency(self, value: &str, code: &str) -> Result<String, LocaleError> {
        let decimal = value.parse::<Decimal>().map_err(|_| LocaleError("金额不是十进制数".into()))?;
        let currency: CurrencyType = code.parse().map_err(|_| LocaleError(format!("货币代码无效 {code}")))?;
        let region = self.region.get();
        if let Some(fmt) = region.currencies.borrow().get(&currency) {
            return Ok(fmt.format_fixed_decimal(&decimal).to_string());
        }
        let fmt = CurrencyFormatter::try_new_symbol((&region.locale).into(), currency, Default::default())
            .map_err(|e| LocaleError(format!("无法格式化 {code} {e}")))?;
        let out = fmt.format_fixed_decimal(&decimal).to_string();
        let mut cache = region.currencies.borrow_mut();
        if cache.len() >= MAX_CACHED_CURRENCIES {
            cache.clear();
        }
        cache.insert(currency, fmt);
        Ok(out)
    }

    /// 把公历日期按当前区域的日历和顺序显示。
    pub fn date(self, value: Date) -> Result<String, LocaleError> {
        let date = icu_calendar::Date::try_new_gregorian(value.year(), value.month(), value.day())
            .map_err(|e| LocaleError(e.to_string()))?;
        Ok(self.region.with(|r| r.dates.format(&date).to_string()))
    }

    /// 使用区域的小时制，不做时区转换。
    pub fn time(self, value: Time) -> String {
        let time = icu_time::Time::try_new(value.hour(), value.minute(), value.second(), 0).expect("合法的时间");
        self.region.with(|r| r.times.format(&time).to_string())
    }
}
