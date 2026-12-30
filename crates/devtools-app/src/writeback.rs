//! 每次只替换一处声明值。只有确认操作才写磁盘，撤销和重做也核对文件版本。
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use devtools::protocol::{DeclarationSite, ElementDetail, PropInfo, Source};
use markup_syntax::source_stamp;

use crate::model::Model;

#[derive(Clone, Debug)]
pub(crate) struct Patch {
    pub node: u64,
    pub property: String,
    pub site: DeclarationSite,
    pub value: String,
    pub before: String,
    pub after: String,
    file: PathBuf,
    result_stamp: u64,
}

fn file_path(root: &Path, file: &str) -> Result<PathBuf, String> {
    if root.as_os_str().is_empty() {
        return Err("应用未提供工作目录".into());
    }
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let path = root.join(file);
    if path.is_symlink() {
        return Err("不能写入符号链接".into());
    }
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(root) || !matches!(path.extension().and_then(|s| s.to_str()), Some("aur" | "aurs")) || !path.is_file() {
        return Err("只能写入应用工作目录内的 .aur 和 .aurs 文件".into());
    }
    Ok(path)
}

fn checked(path: &Path, stamp: u64) -> Result<String, String> {
    let src = fs::read_to_string(path).map_err(|e| e.to_string())?;
    if source_stamp(&src) != stamp {
        return Err("文件已由其他操作修改，请等待热重载后重新预览".into());
    }
    Ok(src)
}

pub(crate) fn changed<'a>(detail: &'a ElementDetail, name: &str) -> Option<&'a PropInfo> {
    let fields: &[&str] = match name {
        "padding" => &["padding_top", "padding_right", "padding_bottom", "padding_left"],
        "margin" => &["margin_top", "margin_right", "margin_bottom", "margin_left"],
        "inset" => &["inset_top", "inset_right", "inset_bottom", "inset_left"],
        "radius" | "radii" => &["radius_top_left", "radius_top_right", "radius_bottom_right", "radius_bottom_left"],
        "gap" => &["gap_y", "gap_x"],
        "size" => &["width", "height"],
        "border" => &["border_width", "border_color"],
        "position" => &["inset_left", "inset_top"],
        "translation" => &["translation_x", "translation_y"],
        _ => &[],
    };
    detail.props.iter().find(|p| p.source == Source::Edited && (p.name == name || fields.contains(&p.name.as_str())))
}

fn compose(site: &DeclarationSite, name: &str, value: &str, old: &str) -> Result<String, String> {
    if name == site.property {
        let next = replacement(name, value, old)?;
        if site.attribute && !old.starts_with('"') && (next.contains('(') || next.contains(char::is_whitespace)) {
            return Ok(format!("{next:?}"));
        }
        return Ok(next);
    }
    let body = old.trim_matches('"');
    let mut parts = markup_syntax::values::expand_text(&site.property, body)?;
    if parts.is_empty() {
        let keys: &[&str] = match site.property.as_str() {
            "padding" => &["padding_top", "padding_right", "padding_bottom", "padding_left"],
            "radius" | "radii" => &["radius_top_left", "radius_top_right", "radius_bottom_right", "radius_bottom_left"],
            "gap" => &["gap_y", "gap_x"],
            _ => return Err("不能拆开该声明".into()),
        };
        parts.extend(keys.iter().map(|&key| (key, body)));
    }
    let index = parts.iter().position(|(key, _)| *key == name).ok_or("修改与声明不对应")?;
    let new = replacement(name, value, parts[index].1)?;
    parts[index].1 = &new;
    let composed = parts.iter().map(|(_, v)| *v).collect::<Vec<_>>().join(" ");
    if let Some(problem) = markup_syntax::style_value_problem(&site.property, &composed) {
        return Err(problem);
    }
    if site.attribute || old.starts_with('"') { Ok(format!("{composed:?}")) } else { Ok(composed) }
}

fn replacement(name: &str, value: &str, old: &str) -> Result<String, String> {
    use aureole::property::PropId;
    let value = value.trim();
    let id = PropId::from_name(name).filter(|id| id.metadata().styleable).ok_or("属性不能写入样式表")?;
    if value.is_empty() || value.contains([';', '{', '}', '\n', '\r', '$', '\\']) || value.contains("/*") || value.contains("//") {
        return Err("只支持单个样式字面量".into());
    }
    if let Some(error) = markup_syntax::style_value_problem(name, value) {
        return Err(error);
    }
    id.metadata().parse(markup_syntax::values::scalar(name, value)).map_err(|e| e.to_string())?;
    let mut text = value.to_owned();
    let quoted = old.starts_with('"') && old.ends_with('"');
    let plain = old.trim_matches('"');
    if plain.ends_with("px") && value.parse::<f32>().is_ok() {
        text.push_str("px");
    }
    if quoted {
        text = format!("{text:?}");
    }
    Ok(text)
}

impl Patch {
    pub fn prepare(root: &Path, node: u64, site: DeclarationSite, property: String, value: String) -> Result<Self, String> {
        if !site.writable {
            return Err("此处是表达式、令牌或组合调用，只支持跳转".into());
        }
        let file = file_path(root, &site.location.file)?;
        let mut src = checked(&file, site.stamp)?;
        let [start, end] = site.range;
        let before = src.get(start..end).ok_or("源码位置无效")?.to_owned();
        let prefix = src[..start].trim_end().trim_end_matches('{').trim_end();
        let field = prefix.strip_suffix([':', '=']).ok_or("这里没有直接声明")?.trim_end();
        let previous = field.strip_suffix(&site.property).ok_or("源码中的属性名称不符")?;
        if previous.chars().next_back().is_some_and(markup_syntax::lexer::is_ident_continue) {
            return Err("源码中的属性名称不符".into());
        }
        if before.is_empty() || before.contains('$') || before.contains(['\n', '\r', ';']) {
            return Err("声明值无法安全替换".into());
        }
        let after = compose(&site, &property, &value, &before)?;
        if after == before {
            return Err("源码已是这个值".into());
        }
        src.replace_range(start..end, &after);
        if file.extension().is_some_and(|e| e == "aur") {
            let ir = markup_syntax::parse_aur(&src).map_err(|e| e.message)?;
            if let Some(err) = markup_syntax::validate_view_structure(&ir).first() {
                return Err(err.message.clone());
            }
        }
        let result_stamp = source_stamp(&src);
        Ok(Self { node, property, site, file, value, before, after, result_stamp })
    }

    fn write(&self, root: &Path, reverse: bool) -> Result<(), String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let file = file_path(root, &self.site.location.file)?;
        if self.file != file {
            return Err("文件路径已改变".into());
        }
        let (stamp, from, to) =
            if reverse { (self.result_stamp, &self.after, &self.before) } else { (self.site.stamp, &self.before, &self.after) };
        let mut src = checked(&file, stamp)?;
        let start = self.site.range[0];
        if src.get(start..start + from.len()) != Some(from) {
            return Err("声明已改变".into());
        }
        src.replace_range(start..start + from.len(), to);
        let permissions = file.metadata().map_err(|e| e.to_string())?.permissions();
        if permissions.readonly() {
            return Err("文件是只读的".into());
        }
        let temp = file.with_file_name(format!(".aureole-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut handle = fs::File::create_new(&temp).map_err(|e| e.to_string())?;
        let result = (|| {
            handle.set_permissions(permissions).map_err(|e| e.to_string())?;
            handle.write_all(src.as_bytes()).and_then(|()| handle.sync_all()).map_err(|e| e.to_string())?;
            drop(handle);
            checked(&file, stamp)?;
            fs::rename(&temp, &file).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

#[derive(Default)]
pub(crate) struct History {
    pub draft: Option<Patch>,
    pub undo: Vec<Patch>,
    pub redo: Vec<Patch>,
    waiting: Option<Patch>,
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Confirm,
    Undo,
    Redo,
}

impl Model {
    fn project(self) -> Result<PathBuf, String> {
        self.connected.with_untracked(|app| app.as_ref().map(|app| PathBuf::from(&app.cwd))).ok_or("连接已断开".into())
    }

    pub(crate) fn preview(self, id: u64, site: DeclarationSite) {
        let result = self.project().and_then(|root| {
            let (prop, value) = self
                .detail
                .with_untracked(|d| {
                    let p = changed(d.as_ref().filter(|d| d.id == id)?, &site.property)?;
                    Some((p.name.clone(), p.value.clone()))
                })
                .ok_or("请先现场修改对应属性")?;
            Patch::prepare(&root, id, site, prop, value)
        });
        match result {
            Err(err) => self.notice.set(Some(err)),
            Ok(patch) => self.history.update(|s| s.draft = Some(patch)),
        }
    }

    pub(crate) fn write_source(self, action: Action) {
        let patch = self.history.with_untracked(|s| match action {
            Action::Confirm => s.draft.clone(),
            Action::Undo => s.undo.last().cloned(),
            Action::Redo => s.redo.last().cloned(),
        });
        let Some(patch) = patch else {
            return;
        };
        if matches!(action, Action::Confirm)
            && !self.detail.with_untracked(|d| {
                d.as_ref().is_some_and(|d| {
                    d.id == patch.node
                        && d.sources.contains(&patch.site)
                        && d.props.iter().any(|p| p.name == patch.property && p.source == Source::Edited && p.value == patch.value)
                })
            })
        {
            self.notice.set(Some("选区或现场值已变，请重新预览".into()));
            return;
        }
        if let Err(err) = self.project().and_then(|root| patch.write(&root, matches!(action, Action::Undo))) {
            self.notice.set(Some(err));
            return;
        }
        self.history.update(|s| {
            s.draft = None;
            match action {
                Action::Confirm => {
                    s.redo.clear();
                    s.waiting = Some(patch.clone());
                    s.undo.push(patch);
                    if s.undo.len() > 64 {
                        s.undo.remove(0);
                    }
                }
                Action::Undo => {
                    s.undo.pop();
                    s.redo.push(patch);
                }
                Action::Redo => {
                    s.redo.pop();
                    s.undo.push(patch);
                }
            }
        });
        self.notice.set(Some("已更新源码，等待应用热重载".into()));
    }

    pub(crate) fn reconcile_write(self, d: &ElementDetail) {
        let finished = self.history.with_untracked(|s| {
            let p = s.waiting.as_ref()?;
            (p.node == d.id
                && d.sources.iter().any(|site| site.location.file == p.site.location.file && site.stamp == p.result_stamp))
            .then(|| (p.property.clone(), p.value.clone()))
        });
        if let Some((name, value)) = finished {
            self.history.update(|s| s.waiting = None);
            if d.props.iter().any(|p| p.name == name && p.source == Source::Edited && p.value == value) {
                self.restore_property(d.id, Some(&name));
            }
        }
    }
}
