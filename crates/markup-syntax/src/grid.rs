//! 供过程宏和编辑器使用的网格语法检查。尺寸表达式沿用普通长度的检查。
use crate::validate::length_text_problem;
use crate::values::{motion_segments, split_value_items};

fn name(s: &str) -> bool {
    !matches!(s, "auto" | "none" | "span")
        && s.starts_with(|c: char| c == '_' || c.is_alphabetic())
        && s.chars().all(|c| c == '_' || c == '-' || c.is_alphanumeric())
}

pub(super) fn area(value: &str) -> Option<String> {
    (!name(value)).then(|| format!("无效网格区域名 `{value}`"))
}

pub(super) fn areas(mut rest: &str) -> Result<(), String> {
    if rest == "none" {
        return Ok(());
    }
    // 逐行检查连续区间。再次出现的区域必须与上一行同宽、同位置。
    let mut previous = std::collections::HashMap::new();
    let mut width = None;
    let mut y = 0;
    while !rest.is_empty() {
        let Some(q @ ('"' | '\'')) = rest.chars().next() else { return Err("网格区域的每一行都需要引号".into()) };
        let (row, tail) = rest[1..].split_once(q).ok_or("网格区域引号未闭合")?;
        rest = tail.trim_start();
        let mut x = 0;
        let mut cells = row.split_whitespace().peekable();
        while let Some(cell) = cells.next() {
            let start = x;
            x += 1;
            while cells.next_if_eq(&cell).is_some() {
                x += 1;
            }
            if cell == "." {
                continue;
            }
            if let Some(problem) = area(cell) {
                return Err(problem);
            }
            if previous.insert(cell, (y + 1, start, x)).is_some_and(|last| last != (y, start, x)) {
                return Err(format!("区域 `{cell}` 必须是完整矩形"));
            }
        }
        if x == 0 || x > 2048 || y >= 2048 || width.replace(x).is_some_and(|w| w != x) {
            return Err("区域每行必须等宽且非空，最多 2048 行和 2048 列".into());
        }
        y += 1;
    }
    if y == 0 {
        return Err("网格区域至少需要一行".into());
    }
    Ok(())
}

pub(super) fn place(value: &str) -> Option<String> {
    let mut span = false;
    for (index, edge) in value.split('/').map(str::trim).enumerate() {
        if index > 1 {
            return Some("网格位置最多指定起止两条线".into());
        }
        if edge == "auto" || name(edge) || edge.parse::<i16>().is_ok_and(|n| n != 0) {
            continue;
        }
        if !span && edge.strip_prefix("span ").is_some_and(|v| v.trim().parse::<u16>().is_ok_and(|n| n > 0)) {
            span = true;
            continue;
        }
        return Some(format!("无效网格位置 `{edge}`"));
    }
    None
}

pub(super) fn tracks(value: &str, group: bool) -> Result<usize, String> {
    if !group && matches!(value, "none" | "subgrid") {
        return Ok(0);
    }
    let mut count = 0;
    let mut automatic = false;
    for part in split_value_items(value) {
        if !group && let Some(line) = part.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if !name(line) {
                return Err(format!("无效网格线 `{part}`"));
            }
            continue;
        }
        let call = part.strip_suffix(')').and_then(|s| s.split_once('('));
        count += match call {
            Some(("min_max", inner)) => {
                let args: Vec<_> = motion_segments(inner).collect();
                let [lo, hi] = args.as_slice() else { return Err("min_max 需要下限和上限".into()) };
                if lo.ends_with("fr") {
                    return Err("轨道下限不能是 fr".into());
                }
                if let Some(msg) = length_text_problem(lo).or_else(|| length_text_problem(hi)) {
                    return Err(msg);
                }
                1
            }
            Some(("repeat", inner)) if !group => {
                let (n, body) = inner.split_once(',').ok_or("repeat 需要次数和轨道")?;
                let n = n.trim().parse::<usize>().ok().filter(|n| (1..=2048).contains(n)).ok_or("repeat 次数需要 1 到 2048")?;
                n * tracks(body, true)?
            }
            Some(("auto_fit" | "auto_fill", body)) if !automatic && !group => {
                automatic = true;
                tracks(body, true)?
            }
            Some(("repeat" | "auto_fit" | "auto_fill", _)) => return Err("重复组不能嵌套，每轴最多一个自动重复组".into()),
            _ => {
                if let Some(msg) = length_text_problem(part) {
                    return Err(msg);
                }
                1
            }
        };
        if count > 2048 {
            return Err("网格模板超过 2048 条轨道".into());
        }
    }
    if count == 0 {
        return Err("网格模板需要至少一条轨道".into());
    }
    Ok(count)
}
