//! 表格剪贴板和 CSV。使用调用方选择的分隔符分列，换行分行，带分隔符或引号的字段使用双引号转义。
use super::TableError;

pub(crate) fn field(delimiter: char, out: &mut String, value: &str) {
    if value.contains([delimiter, '\n', '\r', '"']) {
        out.push('"');
        for c in value.chars() {
            if c == '"' {
                out.push(c);
            }
            out.push(c);
        }
        out.push('"');
    } else {
        out.push_str(value);
    }
}

pub(crate) fn parse(delimiter: char, text: &str, height: usize, width: usize) -> Result<Vec<Vec<String>>, TableError> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        if rows.len() >= height || row.len() >= width {
            return Err(TableError::OutOfBounds);
        }
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                match chars.next() {
                    None => return Err(TableError::InvalidText),
                    Some('"') if chars.next_if_eq(&'"').is_none() => break,
                    Some(c) => value.push(c),
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| *c != delimiter && !matches!(c, '\r' | '\n')) {
                value.push(c);
            }
        }
        row.push(value);
        match chars.next() {
            Some(c) if c == delimiter => continue,
            Some('\r') => { chars.next_if_eq(&'\n'); }
            Some('\n') | None => {}
            _ => return Err(TableError::InvalidText),
        }
        if rows.first().is_some_and(|first: &Vec<String>| first.len() != row.len()) {
            return Err(TableError::InvalidText);
        }
        rows.push(std::mem::take(&mut row));
        if chars.peek().is_none() {
            return Ok(rows);
        }
    }
}
