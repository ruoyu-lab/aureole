//! 逐节点序列化同帧报告。消费原始快照，不在内存中另建 JSON 树及整份字符串。
use super::{FrameStats, Harness, bounds_array};
use aureole_core::testing::StyleSnapshot;
use serde::{Serialize, Serializer};
use std::io::{self, BufWriter, Write};
use std::path::Path;

#[derive(Serialize)]
struct Report<'a> {
    viewport: [f32; 2],
    scale: f32,
    dark: bool,
    frame: Metrics,
    nodes: Nodes<'a>,
}

#[derive(Serialize)]
struct Metrics {
    layout_us: u128,
    paint_us: u128,
    render_us: u128,
    quads: usize,
    layers: usize,
    canvas: usize,
}

pub(super) struct Nodes<'a>(pub(super) &'a Harness);

impl Serialize for Nodes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.probe.style_snapshot().into_iter().map(Node::from))
    }
}

#[derive(Serialize)]
struct Node {
    name: Option<String>,
    kind: &'static str,
    depth: usize,
    summary: Option<String>,
    layout: [f32; 4],
    focused: bool,
    exiting: bool,
    hovered: bool,
    animating: bool,
    tag: Option<String>,
    part: Option<String>,
    classes: Vec<String>,
    padding: [f32; 4],
    margin: [f32; 4],
    font: Option<[f32; 2]>,
    paint: Paint,
    #[serde(serialize_with = "sources")]
    sources: Vec<(&'static str, &'static str)>,
    rules: Vec<Rule>,
}

fn sources<S: Serializer>(items: &[(&str, &str)], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_map(items.iter().copied())
}

#[derive(Serialize)]
struct Paint {
    background: String,
    color: String,
    border_color: String,
    radius: f32,
    radii: [f32; 4],
    border: f32,
    opacity: f32,
}

#[derive(Serialize)]
struct Rule {
    selector: String,
    depth: usize,
    order: u32,
    specificity: (u16, u16),
    properties: Vec<&'static str>,
    applied: Vec<&'static str>,
}

impl From<StyleSnapshot> for Node {
    fn from(entry: StyleSnapshot) -> Self {
        let fill = |v: &aureole_core::Fill| match v {
            aureole_core::Fill::Color(color) => color.to_hex_string(),
            other => aureole_core::property::BACKGROUND
                .metadata()
                .format(&aureole_core::property::AnyValue::new(other.clone()))
                .unwrap_or_default(),
        };
        let edges = |e: crate::Edges| [e.top, e.right, e.bottom, e.left];
        let item = entry.info;
        let n = item.node;
        let p = item.paint;
        Self {
            name: n.name,
            kind: n.kind,
            depth: n.depth,
            summary: n.summary,
            layout: bounds_array(item.window_bounds),
            focused: n.flags.focused,
            exiting: n.flags.exiting,
            hovered: n.flags.hovered,
            animating: n.flags.animating,
            tag: entry.tag,
            part: entry.part,
            classes: entry.classes,
            padding: edges(item.padding),
            margin: edges(item.margin),
            font: item.font,
            paint: Paint {
                background: fill(&p.background),
                color: fill(&p.color),
                border_color: fill(&p.border_color),
                radius: p.radius,
                radii: p.radii,
                border: p.border_width,
                opacity: p.opacity,
            },
            sources: entry.sources,
            rules: entry
                .rules
                .into_iter()
                .map(|r| Rule {
                    selector: r.selector,
                    depth: r.depth,
                    order: r.order,
                    specificity: r.specificity,
                    properties: r.properties,
                    applied: r.applied,
                })
                .collect(),
        }
    }
}

pub(super) fn save(
    dest: &Path,
    h: &Harness,
    viewport: [f32; 2],
    scale: f32,
    stats: &FrameStats,
    render_us: u128,
) -> io::Result<()> {
    let report = Report {
        viewport,
        scale,
        dark: aureole_core::appearance().is_dark(),
        nodes: Nodes(h),
        frame: Metrics {
            layout_us: stats.layout_time.as_micros(),
            paint_us: stats.paint_time.as_micros(),
            render_us,
            quads: stats.quads,
            layers: stats.layers,
            canvas: stats.canvas_draws,
        },
    };
    let mut file = BufWriter::new(std::fs::File::create(dest)?);
    serde_json::to_writer(&mut file, &report)?;
    file.flush()
}
