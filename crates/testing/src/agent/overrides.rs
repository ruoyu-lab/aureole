//! 只在预览进程内应用临时样式。
use aureole_core::{
    Fill, Length,
    property::{AnyValue, PropId},
};
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor},
};
use std::io::Read;
use std::path::Path;

const MAX_BYTES: u64 = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    target: String,
    #[serde(deserialize_with = "properties")]
    properties: Vec<(String, String)>,
}

// 直接读键值对，避免 JSON 解析器用后值静默替换重复字段。
fn properties<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, String)>, D::Error> {
    struct Pairs;
    impl<'de> Visitor<'de> for Pairs {
        type Value = Vec<(String, String)>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("样式属性与字符串值的对象")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut entries = Vec::new();
            while let Some((key, value)) = map.next_entry::<String, String>()? {
                if entries.len() >= 12 || entries.iter().any(|(name, _)| name == &key) {
                    return Err(M::Error::custom("属性重复或超过 12 项"));
                }
                entries.push((key, value));
            }
            if entries.is_empty() {
                return Err(M::Error::custom("没有临时属性"));
            }
            Ok(entries)
        }
    }
    d.deserialize_map(Pairs)
}

fn property(key: &str, raw: &str) -> Result<(PropId, AnyValue), String> {
    let invalid = || format!("无效的临时样式 {key}");
    let raw = raw.trim();
    let value = match key {
        "color" | "background" | "border_color" => {
            if !raw.starts_with('#')
                || !matches!(raw.len(), 4 | 5 | 7 | 9)
                || !raw[1..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid());
            }
            let color = PropId::BACKGROUND
                .metadata()
                .parse(raw)
                .map_err(|_| invalid())?;
            if !matches!(color.get::<Fill>(), Some(Fill::Color(_))) {
                return Err(invalid());
            }
            color
        }
        "width" | "height" | "padding" | "gap" | "border_width" | "radius" | "opacity"
        | "font_size" | "font_weight" => {
            let n = raw.parse::<f32>().map_err(|_| invalid())?;
            let range = match key {
                "opacity" => 0.0..=1.0,
                "font_size" => 1.0..=256.0,
                "font_weight" => 100.0..=900.0,
                "width" | "height" => 0.0..=8192.0,
                _ => 0.0..=1024.0,
            };
            if !range.contains(&n) {
                return Err(invalid());
            }
            if matches!(key, "width" | "height" | "padding" | "gap") {
                AnyValue::new(Length::Px(n))
            } else {
                AnyValue::new(n)
            }
        }
        _ => return Err(format!("不允许覆盖属性 {key}")),
    };
    Ok((PropId::from_name(key).ok_or_else(invalid)?, value))
}

pub(super) fn read(
    file: &str,
    destinations: &[Option<&str>],
) -> Result<(String, Vec<(PropId, AnyValue)>), String> {
    let src = Path::new(file);
    let resolved = src.canonicalize().map_err(|e| e.to_string())?;
    if destinations
        .iter()
        .flatten()
        .any(|dest| Path::new(dest).canonicalize().is_ok_and(|p| p == resolved))
    {
        return Err("临时属性输入必须与输出文件分开".into());
    }
    let meta = src.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err("临时属性需要不超过 8 KiB 的普通文件".into());
    }
    let mut data = Vec::new();
    std::fs::File::open(src)
        .and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    if data.len() > MAX_BYTES as usize {
        return Err("临时属性文件过大".into());
    }
    parse(&data)
}

pub(super) fn parse(data: &[u8]) -> Result<(String, Vec<(PropId, AnyValue)>), String> {
    if data.len() > MAX_BYTES as usize {
        return Err("临时属性过大".into());
    }
    let req: Request = serde_json::from_slice(data).map_err(|e| format!("无效的临时属性 {e}"))?;
    if req.target.trim().is_empty()
        || req.target.len() > 256
        || req.target.contains(char::is_control)
    {
        return Err("无效的元素名称".into());
    }
    let props = req
        .properties
        .iter()
        .map(|(k, v)| property(k, v))
        .collect::<Result<_, _>>()?;
    Ok((req.target, props))
}
