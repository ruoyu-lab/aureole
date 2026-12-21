//! 只发送文件标识和字节范围，原文由开发工具在本地读取。动态绑定和组合调用只可定位。
use aureole_core::StyleOrigin;
use markup_syntax::{DeclIr, ExprIr, LineIndex, NodeIr, Span, schema};
use std::rc::Rc;

pub(crate) struct Document<'a> {
    file: Rc<str>,
    src: &'a str,
    stamp: u64,
    index: LineIndex,
}

impl<'a> Document<'a> {
    pub fn new(path: &str, src: &'a str) -> Self {
        Self { file: path.into(), src, stamp: markup_syntax::source_stamp(src), index: LineIndex::new(src) }
    }

    fn site(&self, property: &str, span: Span, writable: bool) -> Option<StyleOrigin> {
        let value = self.src.get(span.start..span.end)?;
        let loc = self.index.line_col(self.src, span.start);
        Some(StyleOrigin {
            file: self.file.clone(),
            property: property.to_owned(),
            range: [span.start, span.end],
            line: loc.line as u32,
            column: loc.col as u32,
            stamp: self.stamp,
            attribute: false,
            writable: writable && !value.contains('$') && !value.contains("/*") && !value.contains('\n'),
        })
    }

    pub fn declarations(&self, decls: &[DeclIr]) -> Vec<StyleOrigin> {
        decls
            .iter()
            .filter_map(|d| {
                let raw = self.src.get(d.span.start..d.span.end)?;
                if !raw.starts_with(&d.prop) {
                    return self.site(&d.prop, d.span, false);
                }
                let value = raw.split_once(':')?.1.trim_start();
                let begin = d.span.end - value.len();
                let value = value.trim_end_matches(';').trim_end();
                let editable = !value.is_empty() && value == d.value && d.prop != "animation";
                self.site(&d.prop, Span::new(begin, begin + value.len()), editable)
            })
            .collect()
    }

    pub fn node(&self, node: &NodeIr) -> Vec<StyleOrigin> {
        let NodeIr::Element(el) = node else { return Vec::new() };
        let mut sites: Vec<_> = self.site("", Span::new(el.span.start, el.span.start), false).into_iter().collect();
        sites.extend(self.declarations(&el.style));
        for attr in &el.attrs {
            if schema::is_style_prop(&attr.name)
                && let Some(mut site) = self.site(&attr.name, attr.value.span(), matches!(attr.value, ExprIr::Literal(..)))
            {
                site.attribute = true;
                sites.push(site);
            }
        }
        sites
    }
}
