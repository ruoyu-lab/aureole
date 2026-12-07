//! 过程宏的相对路径解析：优先基于调用处 `.rs` 文件所在目录（`Span::call_site().local_file()`），
//! 支持 `#[aureole::view]` 自动查找同目录同名 `.aur`，以及相对路径的 `.aur` / `.aurs` 定位。

use std::path::{Path, PathBuf};

use proc_macro::Span;

/// 解析视图或样式表文件路径。
///
/// - `explicit = None`：从调用处 `.rs` 文件推导同目录同名 `.<default_ext>`；
/// - `explicit = Some(rel)`：优先相对于调用处 `.rs` 所在目录，其次相对于 `CARGO_MANIFEST_DIR`。
pub fn resolve_asset_path(explicit: Option<&str>, default_ext: &str) -> Result<PathBuf, String> {
    let caller_file = find_caller_file();
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").ok().map(PathBuf::from);

    if let Some(rel) = explicit {
        let rel_path = Path::new(rel);
        if rel_path.is_absolute() {
            return canonical_or_keep(rel_path.to_path_buf());
        }
        if let Some(caller_dir) = caller_file.as_deref().and_then(Path::parent) {
            let candidate = caller_dir.join(rel_path);
            if candidate.exists() {
                return canonical_or_keep(candidate);
            }
        }
        if let Some(mdir) = &manifest_dir {
            let candidate = mdir.join(rel_path);
            if candidate.exists() {
                return canonical_or_keep(candidate);
            }
        }
        // 即使文件尚不存在，也给出最有意义的预期路径以便清晰报错
        if let Some(caller_dir) = caller_file.as_deref().and_then(Path::parent) {
            return Ok(caller_dir.join(rel_path));
        }
        if let Some(mdir) = manifest_dir {
            return Ok(mdir.join(rel_path));
        }
        return Ok(rel_path.to_path_buf());
    }

    // 省略路径时自动定位同目录同名 `.aur`
    let Some(caller) = caller_file else {
        return Err("无法自动定位当前 `.rs` 文件路径，请显式传入路径，例如 `#[aureole::view(\"./panel.aur\")]`".to_owned());
    };
    let target = caller.with_extension(default_ext);
    canonical_or_keep(target)
}

/// 解析 `.aur` 内部 `use "./foo.aurs"` / `<style src="./foo.aurs" />` 相对 `.aur` 文件的路径。
pub fn resolve_relative_to(base_file: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let candidate = base_file.parent().map_or_else(|| p.to_path_buf(), |d| d.join(p));
    candidate.canonicalize().unwrap_or(candidate)
}

fn find_caller_file() -> Option<PathBuf> {
    let raw = Span::call_site().local_file()?;
    if raw.is_absolute() && raw.exists() {
        return Some(raw);
    }
    if raw.exists() {
        return raw.canonicalize().ok().or(Some(raw));
    }
    // Cargo 工作区编译时 `local_file()` 通常相对于工作区根目录，从 CARGO_MANIFEST_DIR 向上回溯查找
    if let Ok(mdir) = std::env::var("CARGO_MANIFEST_DIR") {
        let mut cur = PathBuf::from(mdir);
        loop {
            let candidate = cur.join(&raw);
            if candidate.exists() {
                return candidate.canonicalize().ok().or(Some(candidate));
            }
            if !cur.pop() {
                break;
            }
        }
    }
    Some(raw)
}

fn canonical_or_keep(p: PathBuf) -> Result<PathBuf, String> {
    Ok(p.canonicalize().unwrap_or(p))
}
