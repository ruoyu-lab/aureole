//! 比较确定性离屏图，报告物理像素及其覆盖的命名元素。只保存变化像素的遮罩。
use crate::{Harness, Screenshot};
use serde_json::{Value, json};

pub(super) fn compare(
    h: &Harness,
    current: &Screenshot,
    scale: f32,
    base: &str,
    mask: &str,
    tolerance: u8,
) -> Result<Value, String> {
    let shape = image::image_dimensions(base).map_err(|e| format!("无法读取基准图 {base}，{e}"))?;
    if shape != (current.width, current.height) {
        return Ok(
            json!({"passed":false,"expected":shape,"actual":[current.width,current.height]}),
        );
    }
    let previous = image::open(base).map_err(|e| e.to_string())?.into_rgba8();
    let mut bounds = [current.width, current.height, 0, 0];
    let mut count = 0;
    let mut diff = Screenshot {
        width: current.width,
        height: current.height,
        pixels: previous.into_raw(),
    };
    for (i, (a, b)) in current
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(diff.pixels.as_mut_slice().as_chunks_mut::<4>().0)
        .enumerate()
    {
        if a.iter()
            .zip(b.iter())
            .any(|(a, b)| a.abs_diff(*b) > tolerance)
        {
            let x = i as u32 % current.width;
            let y = i as u32 / current.width;
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x + 1),
                bounds[3].max(y + 1),
            ];
            count += 1;
            *b = [255, 0, 80, 255];
        } else {
            *b = [0; 4];
        }
    }
    if count == 0 {
        return Ok(json!({"passed":true,"changed":0}));
    }
    diff.save_png(mask).map_err(|e| e.to_string())?;
    let names: Vec<_> = h
        .element_tree()
        .nodes
        .into_iter()
        .filter_map(|n| n.name)
        .filter(|n| {
            h.window_bounds(n).is_some_and(|b| {
                b.x * scale < bounds[2] as f32
                    && b.y * scale < bounds[3] as f32
                    && (b.x + b.width) * scale > bounds[0] as f32
                    && (b.y + b.height) * scale > bounds[1] as f32
            })
        })
        .take(64)
        .collect();
    Ok(json!({"passed":false,"changed":count,"bounds":bounds,"elements":names}))
}
