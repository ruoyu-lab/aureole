//! 从指定文案句柄的调用提取字面量键。用语法树跳过注释、字符串和其他对象。
use std::collections::BTreeSet;
use std::path::Path;
use fluent_syntax::ast::Entry;
use syn::{Expr, ExprMethodCall, Lit, visit::Visit};

use super::{Result, fs};

struct Extract<'a> {
    binding: &'a str,
    keys: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Extract<'_> {
    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        if (node.method == "text" || node.method == "format")
            && let Expr::Path(path) = node.receiver.as_ref()
            && path.path.is_ident(self.binding)
            && let Some(Expr::Lit(value)) = node.args.first()
            && let Lit::Str(key) = &value.lit
        {
            self.keys.insert(key.value());
        }
        syn::visit::visit_expr_method_call(self, node);
    }
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("{} {e}", path.display()))
}

impl Extract<'_> {
    fn scan(&mut self, path: &Path) -> Result<()> {
        if path.is_dir() {
            for item in fs::read_dir(path).map_err(|e| e.to_string())? {
                let item = item.map_err(|e| e.to_string())?;
                if item.file_type().map_err(|e| e.to_string())?.is_symlink()
                    || matches!(item.file_name().to_str(), Some("target" | ".git")) {
                    continue;
                }
                self.scan(&item.path())?;
            }
        } else if path.extension().is_some_and(|v| v == "rs") {
            let file = syn::parse_file(&read(path)?).map_err(|e| format!("{} {e}",path.display()))?;
            self.visit_file(&file);
        }
        Ok(())
    }
}

fn keys(source: &str) -> Result<BTreeSet<String>> {
    let resource = fluent_syntax::parser::parse(source).map_err(|(_,e)| format!("文案有误 {e:?}"))?;
    let mut keys = BTreeSet::new();
    for entry in resource.body {
        if let Entry::Message(message) = entry
            && message.value.is_some()
            && !keys.insert(message.id.name.to_owned()) {
            return Err(format!("重复的文案键 {}",message.id.name));
        }
    }
    Ok(keys)
}

pub(super) fn run(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let binding = args.next().ok_or("缺少文案句柄名")?;
    let binding = binding.to_str().ok_or("句柄名不是 UTF-8")?;
    syn::parse_str::<syn::Ident>(binding).map_err(|e| e.to_string())?;
    let mut extract = Extract { binding, keys: BTreeSet::new() };
    extract.scan(Path::new(&args.next().ok_or("缺少源码目录")?))?;
    if extract.keys.is_empty() { return Err(format!("未找到 {binding} 的静态文案键")); }
    let mut errors = Vec::new();
    for key in &extract.keys { println!("{key}"); }
    for path in args {
        let path = Path::new(&path);
        let actual = keys(&read(path)?).map_err(|e| format!("{} {e}",path.display()))?;
        for key in extract.keys.difference(&actual) {
            errors.push(format!("{} 缺少 {key}",path.display()));
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}
