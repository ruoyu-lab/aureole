//! 放置之前的各轮测量：收集子项、抬高自动最小尺寸、确定交叉轴尺寸。
use super::container::Container;
use super::*;

/// 收集流内子项与流外锚点，返回结果可否按单行复用。
#[inline(always)]
pub(super) fn collect(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    container: &Container,
    items: &mut InlineVec<Item, 4>,
    anchors: &mut InlineVec<absolute::Anchor, 2>,
) -> Option<bool> {
    let Container { axis, wrap, baseline, positioned, measuring, count, known, main, cross, align, cross_available, .. } = *container;
    let mut can_reuse =
        !measuring && !wrap && axis.row && !baseline && main.is_some() && cross.is_some();
    for i in 0..count {
        let child = view.node(id).children[i];
        if view.node(child).style.position == Position::Absolute {
            if !positioned {
                return None;
            }
            if !measuring {
                let area = Size {
                    width: known.width?,
                    height: known.height?,
                };
                anchors.push(absolute::resolve(view, child, i as u32, area)?);
            }
            continue;
        }
        if can_reuse && view.node(child).style.overflow != DEFAULT.overflow {
            can_reuse = false;
        }
        if baseline && view.node(child).style.align_self.is_some() {
            return None;
        }
        let next = item(
            view,
            child,
            axis,
            main,
            cross,
            align,
            i as u32,
            wrap,
            cross_available,
        )?;
        if baseline && (next.cross_margin != 0. || next.auto_cross) {
            return None;
        }
        // 小型容器不分配，碰到不支持的首批子项时也不为整张列表预留空间。
        if items.len() == items.capacity() {
            items.reserve_exact(count - i);
        }
        items.push(next);
    }
    Some(can_reuse)
}

/// 只在实际需要收缩时才查询自动最小尺寸。用内容区固有宽高，
/// 并保留原始基准值作为收缩权重。比例传递等复杂情况保持通用路径。
#[inline(always)]
pub(super) fn raise_minima(view: &mut TreeView<'_, '_>, container: &Container, items: &mut [Item]) {
    let Container { axis, cross, cross_available, .. } = *container;
    for i in items.iter_mut().filter(|i| i.auto_min && i.shrink > 0.) {
        if view.node(i.id).style.aspect_ratio.is_some() { continue; }
        let result = view.compute_child(
            i.id,
            LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: axis.request(),
                known_dimensions: axis.size(None, i.cross),
                parent_size: axis.size(None, cross),
                available_space: axis.size(AvailableSpace::MinContent, cross_available),
                ..LayoutInput::HIDDEN
            },
        );
        i.min = i.min.max(axis.split(result.size).0.min(i.basis).min(i.max));
        i.main = i.basis.clamp(i.min, i.max);
        i.auto_min = false;
    }
}

/// 主轴尺寸已定，补齐各子项的交叉轴尺寸。
#[inline(always)]
pub(super) fn cross_sizes(
    view: &mut TreeView<'_, '_>,
    container: &Container,
    items: &mut [Item],
    outer: f32,
    inner: Size<Option<f32>>,
) -> Option<()> {
    let Container { axis, cross_available, .. } = *container;
    for i in items {
        if i.main < axis.split(i.padding.sum_axes()).0 {
            return None;
        }
        let node = view.node(i.id);
        if let Some(ratio) = node.style.aspect_ratio.filter(|v| v.is_finite() && *v > 0.)
            && axis.split(node.style.size).1.is_auto()
        {
            i.cross = Some((if axis.row { i.main / ratio } else { i.main * ratio }).clamp(i.cross_min, i.cross_max));
        }
        if i.cross.is_none() {
            let cross_style = axis.split(view.node(i.id).style.size).1;
            let offer = match cross_style.expand() {
                Dim::MinContent => AvailableSpace::MinContent,
                Dim::MaxContent => AvailableSpace::MaxContent,
                _ => cross_available,
            };
            let result = view.compute_child(
                i.id,
                LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: Axis { row: !axis.row }.request(),
                    known_dimensions: axis.size(Some(i.main), None),
                    known_dimensions_are_definite: axis.size(true, !axis.row),
                    parent_size: inner,
                    available_space: axis.size(AvailableSpace::Definite(outer), offer),
                    ..LayoutInput::HIDDEN
                },
            );
            i.cross = Some(axis.split(result.size).1.clamp(i.cross_min, i.cross_max));
        }
    }
    Some(())
}

/// 预取一行的基线，记下各子项相对最低基线的偏移。正式放置沿用相同约束，直接命中叶子缓存。
#[inline(always)]
pub(super) fn baselines(view: &mut TreeView<'_, '_>, items: &mut [Item], size: Size<f32>, inner: Size<Option<f32>>) {
    let mut max = 0.0_f32;
    for i in items.iter_mut() {
        let height = i.cross.expect("交叉轴已测量");
        let result = view.compute_child(
            i.id,
            LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                known_dimensions: Size {
                    width: Some(i.main),
                    height: Some(height),
                },
                known_dimensions_are_definite: Size {
                    width: true,
                    height: i.cross_definite,
                },
                parent_size: if view.node(i.id).children.is_empty() {
                    Size::NONE
                } else {
                    inner
                },
                available_space: size.map(AvailableSpace::Definite),
                ..LayoutInput::HIDDEN
            },
        );
        i.baseline = result.baselines.first.unwrap_or(height);
        max = max.max(i.baseline);
    }
    for i in items.iter_mut() {
        i.baseline = max - i.baseline;
    }
}
