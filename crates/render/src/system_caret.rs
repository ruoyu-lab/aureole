//! 插入点交给系统闪烁。
//!
//! Metal 驱动给在画东西的进程分一块内存（M4 Pro 上约 113 MB），最后一次画完空闲约 1.1 秒才放掉。输入框的插入点每 0.53 秒
//! 换一次亮灭，每次都要画一帧，有焦点的输入框静置时这块一直占着（只有一个输入框的应用：有焦点 155 MB，没焦点 35 MB）。
//! 原生的应用没有这个问题：插入点闪烁是系统的合成进程做的。
//!
//! 这里也交给系统：渲染线程在一张离屏纹理上画一遍带插入点的这一帧，把插入点那一小块（连同下面的背景，不透明）放进一块
//! IOSurface，挂在窗口的 Metal 图层上面的一个系统图层显示它，系统按同样的节奏（亮 `period` 秒、灭 `period` 秒，
//! 从同一个起点算）显示、隐藏这个图层。窗口里画的那一帧没有插入点。亮的时候看到的是渲染器自己画的像素，和自己闪一样；
//! 之后什么都不画，驱动那块空闲一会儿就放掉。别的东西要重画时，渲染线程在那一帧里自己补画插入点（还在亮的时候），
//! 同一个系统事务里藏起图层，这一帧和图层的变化同时生效。
//!
//! 插入点用画完根以后叠画一个图元的办法画（[`crate::Renderer::set_overlay`]）：只在它不在离屏分组里、后面没有别的东西
//! 盖到它时（[`caret_overlay_fits`]）和它画在显示列表里一样，不是时不交给系统。

use crate::pass::PassSet;
use crate::{DisplayList, Group, LayerTransform, Quad};

/// 插入点在 `time`（统一时钟的秒）是亮着的：从 `epoch` 起亮 `period` 秒、灭 `period` 秒，一直循环
pub fn caret_visible(epoch: f64, period: f64, time: f64) -> bool {
    period <= 0.0 || (((time - epoch).max(0.0) / period) as u64).is_multiple_of(2)
}

/// 插入点 `caret`（亮着时画的图元，`list` 里没有它，有的话排在第 `index` 个）叠画在最后，和画在显示列表里一样：
/// 它不在这一刻要离屏画的分组里（透明度为 1、没有效果的分组直接画在原处，不算：声明了透明度、模糊过渡的面板停下来以后就是这样）；
/// 后面的图元、分组都盖不到它（只描边的环只算那一圈）；后面没有背景模糊。`layers` 是合成层此刻的变换（下标 0 是根层）
pub fn caret_overlay_fits(list: &DisplayList, index: u32, caret: &Quad, layers: &[LayerTransform]) -> bool {
    let layer = |i: u32| layers.get(i as usize).copied().unwrap_or(LayerTransform::IDENTITY);
    let screen = |q: &Quad| crate::plan::transform_bounds(&layer(q.layer), q.bounds());
    // 列表里没有插入点，分组的范围是不算它的：正好从它的位置开始、到它的位置结束的（包括空的分组）分不清它在不在里面，
    // 都算在里面
    let offscreen = |g: &Group| crate::plan::goes_offscreen(g, PassSet::of(g).1, layer(g.layers.start).group_opacity);
    if list.groups.iter().any(|g| g.quads.start <= index && index <= g.quads.end && offscreen(g)) {
        return false;
    }
    let bounds = screen(caret);
    let meets = |b: [f32; 4]| b[0] < bounds[2] && bounds[0] < b[2] && b[1] < bounds[3] && bounds[1] < b[3];
    for q in list.quads.iter().skip(index as usize) {
        if q.kind == Quad::BACKDROP {
            return false;
        }
        if meets(screen(q)) && !ring_misses(q, caret) {
            return false;
        }
    }
    // 后面带模糊的分组：模糊后的内容超出图元的范围
    list.groups.iter().filter(|g| g.quads.start >= index && g.blur > 0.0).all(|g| {
        let spread = 3.0 * g.blur;
        !list.quads[g.quads.start as usize..g.quads.end as usize]
            .iter()
            .any(|q| meets([screen(q)[0] - spread, screen(q)[1] - spread, screen(q)[2] + spread, screen(q)[3] + spread]))
    })
}

/// 插入点那一小块在目标上的范围（物理像素：左、上、宽、高）：图元在屏幕上的范围（含抗锯齿）外扩一个像素，
/// 限制在 `size` 以内。整个在外面时是 `None`
pub fn caret_patch_rect(caret: &Quad, layers: &[LayerTransform], scale: f32, size: [u32; 2]) -> Option<[u32; 4]> {
    let layer = layers.get(caret.layer as usize).copied().unwrap_or(LayerTransform::IDENTITY);
    let b = crate::plan::transform_bounds(&layer, caret.bounds()).map(|v| v * scale);
    let clamp = |v: f32, max: u32| v.clamp(0.0, max as f32) as u32;
    let (left, top) = (clamp(b[0].floor() - 1.0, size[0]), clamp(b[1].floor() - 1.0, size[1]));
    let (right, bottom) = (clamp(b[2].ceil() + 1.0, size[0]), clamp(b[3].ceil() + 1.0, size[1]));
    (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
}

/// 只描边、不填充的形状（焦点环）：插入点在它的那一圈里面（同一层、都没有变换、离圆角和边都隔着一点）时盖不到
fn ring_misses(ring: &Quad, caret: &Quad) -> bool {
    let plain = ring.kind == Quad::SHAPE
        && ring.fill.is_transparent()
        && ring.gradient == 0
        && ring.shadow_color.is_transparent()
        && ring.transform == [1.0, 0.0, 0.0, 1.0]
        && caret.transform == [1.0, 0.0, 0.0, 1.0]
        && ring.layer == caret.layer;
    if !plain {
        return false;
    }
    // 抗锯齿：两边各让一个逻辑像素
    let [x, y, w, h] = ring.rect;
    let inset = ring.border_width.max(0.0) + 1.0;
    let radius = ring.radii.iter().copied().fold(0.0f32, f32::max);
    let [cx, cy, cw, ch] = caret.rect;
    let inside = |[l, t, r, b]: [f32; 4]| cx - 1.0 >= l && cy - 1.0 >= t && cx + cw + 1.0 <= r && cy + ch + 1.0 <= b;
    // 圆角处的内边是弯的：按去掉圆角的横、竖两条带子算
    inside([x + inset + radius, y + inset, x + w - inset - radius, y + h - inset]) || inside([x + inset, y + inset + radius, x + w - inset, y + h - inset - radius])
}

#[cfg(target_os = "macos")]
pub use macos::CaretLayer;

#[cfg(target_os = "macos")]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CGPoint, CGRect, CGSize};
    use objc2_core_graphics::CGColorSpace;
    use objc2_foundation::{NSArray, NSNumber, NSString};
    use objc2_io_surface::{IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceColorSpace, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth};
    use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};
    use objc2_quartz_core::{CAKeyframeAnimation, CALayer, CAMetalLayer, CAMediaTiming, CATransaction, kCAAnimationDiscrete, kCAFilterNearest};

    /// 窗口的 Metal 图层上面的一个系统图层：显示渲染线程画好的插入点那一小块，系统按节奏显示、隐藏它
    pub struct CaretLayer {
        metal: Retained<CAMetalLayer>,
        layer: Retained<CALayer>,
        /// 图层此刻显示的（系统可能还在读，换下来以后才放）
        shown: Option<CFRetained<IOSurfaceRef>>,
        /// 渲染线程正在画的下一块
        next: Option<CFRetained<IOSurfaceRef>>,
    }

    // SAFETY: 只在渲染线程上用（建好以后随渲染线程的状态一起移进去）；系统的图层在没有运行循环的线程上改完手动提交
    // （见 `begin`、`commit`），IOSurface 的引用计数可以在任何线程上改
    unsafe impl Send for CaretLayer {}

    impl CaretLayer {
        /// 挂在 `surface` 的 Metal 图层上面，先藏着。不是 Metal 的表面时是 `None`
        pub fn new(surface: &wgpu::Surface<'_>) -> Option<Self> {
            // SAFETY: 只在这个调用里用底层的表面，拿到图层后自己留一个引用（系统对象的引用计数），不改表面的所有权
            let hal = unsafe { surface.as_hal::<wgpu::hal::api::Metal>() }?;
            let metal = hal.render_layer().lock().clone();
            drop(hal);
            let layer = CALayer::new();
            layer.setHidden(true);
            layer.setOpaque(true);
            // SAFETY: 这两个常量是系统框架导出的，进程的整个生命周期都有效
            unsafe {
                layer.setMagnificationFilter(kCAFilterNearest);
                layer.setMinificationFilter(kCAFilterNearest);
            }
            begin();
            metal.addSublayer(&layer);
            commit();
            Some(Self { metal, layer, shown: None, next: None })
        }

        /// 一块新的 `size`（物理像素）大的 IOSurface，包成 `device` 上能当渲染目标的纹理（`Bgra8Unorm`，颜色空间和窗口的
        /// Metal 图层一样）：
        /// 渲染线程把插入点那一块按原样的字节写进去，之后交给 [`Self::show`]
        pub fn patch(&mut self, device: &wgpu::Device, size: [u32; 2]) -> Option<wgpu::Texture> {
            let [width, height] = size;
            let number = |v: i64| CFNumber::new_i64(v);
            let (w, h, bytes, format) = (number(width.into()), number(height.into()), number(4), number(i64::from(u32::from_be_bytes(*b"BGRA"))));
            // SAFETY: 系统框架导出的常量，进程的整个生命周期都有效
            let keys: [&objc2_core_foundation::CFString; 4] = unsafe { [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat] };
            let values: [&CFNumber; 4] = [&w, &h, &bytes, &format];
            let properties = CFDictionary::from_slices(&keys, &values);
            // SAFETY: 属性是宽、高、每像素字节数、像素格式，值都是数
            let surface = unsafe { IOSurfaceRef::new(properties.as_opaque()) }?;
            // 和窗口的 Metal 图层按同样的颜色空间解读：它标了哪个就标哪个，没标（不做颜色匹配）就不标。
            // 标得不一样时系统合成时多换算一次，颜色差一点
            if let Some(list) = self.metal.colorspace().and_then(|space| CGColorSpace::property_list(&space)) {
                // SAFETY: 键是系统的常量，值是色彩空间的属性表
                unsafe { surface.set_value(kIOSurfaceColorSpace, &list) };
            }
            let descriptor = MTLTextureDescriptor::new();
            // SAFETY: 普通的属性：2D、一层、一级、单采样，大小就是 IOSurface 的
            unsafe {
                descriptor.setTextureType(MTLTextureType::Type2D);
                descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                descriptor.setWidth(width as usize);
                descriptor.setHeight(height as usize);
                descriptor.setMipmapLevelCount(1);
                descriptor.setSampleCount(1);
                descriptor.setArrayLength(1);
                descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
                descriptor.setStorageMode(MTLStorageMode::Managed);
            }
            // SAFETY: 只在 Metal 后端上取出底层设备；用它建的纹理交给同一个设备
            let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }?;
            let raw = hal.raw_device().newTextureWithDescriptor_iosurface_plane(&descriptor, &surface, 0)?;
            // SAFETY: `raw` 是这个设备上刚建的 2D 纹理，格式、层数、级数、大小和下面的描述一致
            let hal_texture = unsafe {
                <wgpu::hal::api::Metal as wgpu::hal::Api>::Device::texture_from_raw(
                    raw,
                    wgpu::TextureFormat::Bgra8Unorm,
                    MTLTextureType::Type2D,
                    1,
                    1,
                    wgpu::hal::CopyExtent { width, height, depth: 1 },
                    None,
                )
            };
            drop(hal);
            let desc = wgpu::TextureDescriptor {
                label: Some("system caret"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            };
            // SAFETY: 底层纹理建在这个设备上，描述和它一致
            let texture = unsafe { device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal_texture, &desc, wgpu::TextureUses::RESOURCE) };
            self.next = Some(surface);
            Some(texture)
        }

        /// 显示上一次 [`Self::patch`] 画好的那一块：放在窗口里 `rect`（物理像素：左、上、宽、高）的位置，`scale` 是缩放系数；
        /// 系统从 `epoch`（统一时钟的秒，macOS 上就是 `CACurrentMediaTime` 的时间）起亮 `period` 秒、灭 `period` 秒地切换。
        /// 要在 [`begin`] 和 [`commit`] 之间调用（和这一帧的呈现一起生效）。没有画好的一块时什么都不做
        pub fn show(&mut self, rect: [u32; 4], scale: f32, epoch: f64, period: f64) {
            let Some(surface) = self.next.take() else { return };
            let scale = f64::from(scale.max(0.01));
            let [x, y, w, h] = rect.map(|v| f64::from(v) / scale);
            // 纵坐标的方向看整条图层链：窗口的视图图层是从上往下数的，Metal 图层自己没标翻转也跟着它
            let bounds = self.metal.bounds();
            let top = if self.metal.contentsAreFlipped() { y } else { bounds.size.height - y - h };
            self.layer.setFrame(CGRect { origin: CGPoint { x, y: top }, size: CGSize { width: w, height: h } });
            self.layer.setContentsScale(scale);
            // SAFETY: IOSurface 可以直接当图层的内容（系统框架的桥接类型）；图层自己留一个引用
            unsafe { self.layer.setContents(Some(&*(CFRetained::as_ptr(&surface).as_ptr().cast::<AnyObject>()))) };
            self.layer.removeAllAnimations();
            let blink = CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
            let values = NSArray::from_retained_slice(&[NSNumber::new_f64(1.0), NSNumber::new_f64(0.0)]);
            let times = NSArray::from_retained_slice(&[NSNumber::new_f64(0.0), NSNumber::new_f64(0.5), NSNumber::new_f64(1.0)]);
            // SAFETY: 关键帧是两个数（亮、灭），时刻是 0、一半、1（不插值的关键帧要多一个）；常量是系统框架导出的
            unsafe {
                blink.setValues(Some(&*(Retained::as_ptr(&values).cast::<NSArray<AnyObject>>())));
                blink.setKeyTimes(Some(&times));
                blink.setCalculationMode(kCAAnimationDiscrete);
            }
            blink.setDuration(2.0 * period);
            blink.setRepeatCount(f32::INFINITY);
            // 起点换成图层自己的时间里、离此刻最近的同相位的时刻（一亮一灭为一轮，往前挪整轮不变相位）：
            // 系统把起始时间 0 当作"现在"，起点很早（还没动过插入点时是 0）时不能直接给
            let now = objc2_quartz_core::CACurrentMediaTime();
            let local = self.layer.convertTime_fromLayer(now, None);
            let cycle = 2.0 * period;
            let begin = local - (now - epoch).rem_euclid(cycle);
            blink.setBeginTime(begin);
            blink.setRemovedOnCompletion(false);
            self.layer.addAnimation_forKey(&blink, Some(&NSString::from_str("blink")));
            self.layer.setHidden(false);
            self.shown = Some(surface);
        }

        /// 藏起来（要在 [`begin`] 和 [`commit`] 之间调用）
        pub fn hide(&mut self) {
            self.layer.setHidden(true);
            self.layer.removeAllAnimations();
            self.shown = None;
        }

        /// 正在显示
        pub fn shown(&self) -> bool {
            self.shown.is_some()
        }
    }

    impl Drop for CaretLayer {
        fn drop(&mut self) {
            begin();
            self.layer.removeFromSuperlayer();
            commit();
        }
    }

    /// 开始改图层：用这个线程的隐式事务（进事务的呈现也挂在它上面，显式开的事务带不走它），不要隐式的过渡动画
    pub fn begin() {
        CATransaction::setDisableActions(true);
    }

    /// 提交 [`begin`] 以后的图层变化和进事务的呈现，一起生效。渲染线程没有运行循环替它提交隐式事务，手动提交
    pub fn commit() {
        CATransaction::flush();
    }
}

#[cfg(target_os = "macos")]
pub use macos::{begin as begin_transaction, commit as commit_transaction};
