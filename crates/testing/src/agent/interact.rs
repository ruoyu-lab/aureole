//! 每行一个请求。先写完图片，再用同目录改名发布报告，读端确认后才能发下一帧。
use super::*;
use std::io::{BufRead, Read, Write};
use std::path::Path;

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    View {
        viewport: [f32; 2],
        scale: f32,
        dark: bool,
    },
    Edit {
        style: Value,
    },
    Input {
        actions: Vec<Action>,
    },
}

pub(super) fn run(
    h: &Harness,
    mut size: [f32; 2],
    bg: Option<Color>,
    mut viewport: scene::Viewport,
    png: &str,
    report: &str,
) -> Result<Value, String> {
    let mut input = std::io::stdin().lock();
    let mut trial = None::<(
        String,
        Vec<(
            aureole_core::property::PropId,
            aureole_core::property::AnyValue,
        )>,
    )>;
    let dest = Path::new(report);
    let tmp = dest.with_extension("pending");
    if tmp == dest || tmp == Path::new(png) {
        return Err("预览输出路径重复".into());
    }
    let publish = || std::fs::rename(&tmp, dest).map_err(|e| e.to_string());
    let mut surface = cpu::Surface::default();
    let mut line = String::new();
    let mut initial = true;
    loop {
        if !initial {
            line.clear();
            let n = input
                .by_ref()
                .take(65537)
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if n > 65536 {
                return Err("交互请求过长".into());
            }
            let mut process = || -> Result<(), String> {
                match serde_json::from_str(&line).map_err(|e| format!("{e}"))? {
                    Request::View {
                        viewport: size_px,
                        scale,
                        dark,
                    } => {
                        if !(0.5..=3.).contains(&scale)
                            || size_px
                                .iter()
                                .any(|n| !(1.0..=4096.).contains(n) || n * scale > 4096.)
                        {
                            return Err("预览尺寸超限".into());
                        }
                        let [w, v] = size_px.map(|n| (n * scale).round().max(1.) as u32);
                        // 字形增量只发送一次。调整输出缓冲区时必须保留已接收的图集。
                        viewport = scene::Viewport {
                            width: w,
                            height: v,
                            scale_factor: scale,
                        };
                        size = size_px;
                        h.set_scale_factor(scale);
                        h.set_system_appearance(if dark {
                            aureole_core::Appearance::Dark
                        } else {
                            aureole_core::Appearance::Light
                        });
                        h.resize(size[0], size[1]);
                    }
                    Request::Edit { style } => {
                        let next = if style.is_null() {
                            None
                        } else {
                            Some(overrides::parse(style.to_string().as_bytes())?)
                        };
                        if let Some((name, props)) = &trial {
                            h.probe.clear_snapshot(
                                name,
                                &props.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
                            );
                        }
                        if let Some((name, props)) = &next
                            && let Err(e) = h.probe.override_snapshot(name, props)
                        {
                            if let Some((name, props)) = &trial {
                                let _ = h.probe.override_snapshot(name, props);
                            }
                            return Err(e);
                        }
                        trial = next;
                    }
                    Request::Input { actions } => apply_inputs(h, actions)?,
                }
                Ok(())
            };
            if let Err(e) = process() {
                std::fs::write(&tmp, json!({"error":e}).to_string()).map_err(|e| e.to_string())?;
                publish()?;
                continue;
            }
        }
        initial = false;
        let stats = settle_frame(h);
        let t = std::time::Instant::now();
        // Surface 保留像素和图集。编码时直接借用，切换视口也不保留上一档分辨率的整帧副本。
        let pixels = surface
            .draw(
                cpu::Snapshot {
                    list: h.display_list(),
                    layers: h.layers(),
                    background: bg.unwrap_or_else(|| aureole_core::theme::palette().background),
                },
                viewport,
                &h.take_atlas_updates(),
            )
            .map_err(|e| e.to_string())?;
        let elapsed = t.elapsed();
        save_png(png, viewport, pixels).map_err(|e| e.to_string())?;
        report::save(
            &tmp,
            h,
            size,
            viewport.scale_factor,
            &stats,
            elapsed.as_micros(),
        )
        .map_err(|e| e.to_string())?;
        publish()?;
    }
    Ok(json!({"closed":true}))
}

fn save_png(
    path: &str,
    viewport: scene::Viewport,
    pixels: &[u8],
) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(
        std::fs::File::create(path)?,
        viewport.width,
        viewport.height,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fastest);
    // 预览帧的界面底色通常沿纵向重复。固定逐行差分，避免对每行重新尝试多种滤波。
    encoder.set_filter(png::Filter::Up);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(32768)?;
    stream.write_all(pixels)?;
    stream.finish()?;
    writer.finish()
}

fn settle_frame(h: &Harness) -> FrameStats {
    h.frame();
    let mut stats = h.wait_images();
    for _ in 0..32 {
        if !h.wants_frames() && !h.is_compositing() {
            break;
        }
        stats = h.frame();
    }
    stats
}

fn apply_inputs(h: &Harness, actions: Vec<Action>) -> Result<(), String> {
    if !(1..=64).contains(&actions.len())
        || actions.iter().any(|a| {
            !matches!(
                a,
                Action::ClickAt { .. }
                    | Action::Click { .. }
                    | Action::Wheel { .. }
                    | Action::Move { .. }
                    | Action::Key { .. }
                    | Action::Type { .. }
            )
        })
    {
        return Err("交互请求需要 1 到 64 条输入事件".into());
    }
    // 每个事件都有自己的布局与事件队列，只略过不能显示的中间图片和调试快照。
    for (i, a) in actions.into_iter().enumerate() {
        if i > 0 {
            settle_frame(h);
        }
        act(h, a, &mut h.frame())?;
    }
    Ok(())
}
