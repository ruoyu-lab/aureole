//! 外部纹理：框架以外的代码在自己的回调里往一张 GPU 纹理里画（内嵌的 CEF 视图把每一帧复制进来），
//! 元素按编号引用它（显示列表里是 [`crate::QuadEffect::Image`]），渲染器采样它。
//!
//! 登记表是进程里共用的一份：纹理建在窗口共用的设备（[`Gpu`]）上，任何线程都能换纹理、报告内容变了。
//! 渲染器每帧开始时对一次版本号：换了纹理的重建绑定组，只是内容变了的让有图片的分组缓存失效。
//! 建在别的设备上的纹理（设备丢失、重新创建以后还没换掉的）不用，那个编号先什么都不画。
//!
//! 新内容在另一张纹理里的（CEF 交来的共享表面）交给渲染线程复制（[`ExternalTexture::copy_from`]）：复制编进渲染线程
//! 这一帧的命令里一起提交。别的线程自己往设备的队列提交的话，会撞上渲染线程重新配置窗口的表面（拖窗口边改大小时，
//! 配置要等队列空下来，期间别的线程一提交就失败，那一帧画不出来）。
//!
//! 共用内存的设备上，源能采样（不是 sRGB 格式）、登记的纹理能当渲染目标时，复制改成画一遍：
//! Metal 上一用拷贝命令驱动就另分约 80 MB，CEF 视图里的内容一直在动时每帧都拷，这一块就一直占着。按位置原样取，字节和拷贝的一样。

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::Gpu;
use crate::copy_pass::CopyPass;
use crate::image::Images;

/// 一张外部纹理的登记：编号、纹理、它建在哪个设备上。丢掉时撤销登记，显示列表里还引用它的图元不再画
#[derive(Debug)]
pub struct ExternalTexture {
    id: u32,
}

struct Entry {
    texture: wgpu::Texture,
    /// 建在哪个设备上（[`Gpu::id`]）
    device: u64,
    /// 颜色怎么存
    colors: Colors,
    /// 换过几次纹理
    replaced: u64,
    /// 内容变过几次（含换纹理）
    content: u64,
    /// 下一帧之前要复制进来的（按给的先后）
    copies: Vec<Copy>,
}

/// 外部纹理里的颜色怎么存，决定着色器采样以后怎么换成线性预乘的颜色
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Colors {
    /// 8 位 sRGB 格式，存的是线性的颜色预乘以后再编码（和图片一样），硬件采样时解码就对了
    Srgb8,
    /// 8 位、不带 sRGB 的格式，存的是 sRGB 编码以后再预乘的颜色（CEF 交来的像素就是这样）：
    /// 着色器先去掉预乘、解码，再按线性预乘。按 sRGB 格式让硬件解码时半透明的地方会偏暗
    EncodedPremultiplied,
    /// 半精度浮点（线性、扩展范围）的 HDR 内容，`peak` 是最亮的分量，供色调映射
    Float16 { peak: f32 },
}

/// 要复制进外部纹理的一块（[`ExternalTexture::copy_from`]）
struct Copy {
    source: wgpu::Texture,
    /// 放在外部纹理里的位置（物理像素）
    origin: [u32; 2],
    /// 复制做完（GPU 上）以后才放掉
    keep: Option<Box<dyn Any + Send>>,
}

struct Registry {
    entries: Mutex<BTreeMap<u32, Entry>>,
    /// 登记表有任何变化时加一：渲染器对得上就不用锁
    revision: AtomicU64,
    /// 所有登记项里待执行的复制总数：为 0 时 `encode_copies` 直接无锁返回
    pending_copies: AtomicUsize,
    next: AtomicU32,
}

static REGISTRY: Registry = Registry { entries: Mutex::new(BTreeMap::new()), revision: AtomicU64::new(0), pending_copies: AtomicUsize::new(0), next: AtomicU32::new(0) };

fn entries() -> std::sync::MutexGuard<'static, BTreeMap<u32, Entry>> {
    REGISTRY.entries.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 登记表此刻的版本：有纹理换了、内容变了、撤销了都会变。渲染线程拿它判断要不要重画
pub fn external_revision() -> u64 {
    REGISTRY.revision.load(Ordering::Acquire)
}

/// 递增全局外部纹理版本号，促使监听外部更新的窗口/渲染线程在下一帧重画
pub(crate) fn bump_revision() {
    REGISTRY.revision.fetch_add(1, Ordering::AcqRel);
}

/// 供同 crate 的 [`crate::gpu_surface`] 按编号登记或替换目标纹理（颜色怎么存见 [`Colors`]）
pub(crate) fn set_for_id(id: u32, gpu: &Gpu, texture: wgpu::Texture, colors: Colors) {
    let mut entries = entries();
    let entry = entries
        .entry(id)
        .or_insert_with(|| Entry { texture: texture.clone(), device: gpu.id(), colors, replaced: 0, content: 0, copies: Vec::new() });
    let previous = std::mem::replace(&mut entry.texture, texture);
    entry.device = gpu.id();
    entry.colors = colors;
    entry.replaced += 1;
    entry.content += 1;
    let discarded = std::mem::take(&mut entry.copies);
    if !discarded.is_empty() {
        REGISTRY.pending_copies.fetch_sub(discarded.len(), Ordering::Release);
    }
    drop(entries);
    bump_revision();
    // 外部所有者的析构可能再次访问登记表，先解锁并发布变更。
    drop((previous, discarded));
}

/// 供同 crate 的 [`crate::gpu_surface`] 在复用既有目标纹理重绘后通知分组缓存作废
pub(crate) fn changed_for_id(id: u32) {
    if let Some(entry) = entries().get_mut(&id) {
        entry.content += 1;
    }
    bump_revision();
}

impl ExternalTexture {
    /// 分配一个编号，还没有纹理（显示列表里引用它时先什么都不画）
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let id = scene::EXTERNAL_TEXTURE_BASE + REGISTRY.next.fetch_add(1, Ordering::Relaxed);
        Self { id }
    }

    /// 显示列表里引用它用的编号（[`crate::QuadEffect::Image`] 的 `texture`）
    pub fn id(&self) -> u32 {
        self.id
    }

    /// 换成 `texture`（第一次给，或者大小变了建了新的）。纹理要建在 `gpu` 上，能当着色器的输入
    /// （`TEXTURE_BINDING`），颜色是预乘的；sRGB 格式的按 sRGB 解码。
    ///
    /// 用 [`Self::copy_from`] 交新内容、纹理又能当渲染目标（`RENDER_ATTACHMENT`）时，共用内存的设备上复制改成画一遍：
    /// 这时 sRGB 格式的纹理要带上不编码的视图格式（`view_formats` 里有 `format.remove_srgb_suffix()`），按原样的字节写
    pub fn set(&self, gpu: &Gpu, texture: wgpu::Texture) {
        set_for_id(self.id, gpu, texture, Colors::Srgb8);
    }

    /// 和 [`Self::set`] 一样，只是 `texture` 是 8 位、不带 sRGB 的格式（`Bgra8Unorm`、`Rgba8Unorm`），
    /// 存的是 sRGB 编码以后再预乘的颜色：CEF、多数系统合成的表面交来的像素是这样。
    /// 着色器采样以后先去掉预乘、解码、再按线性预乘，半透明的地方和别的元素画的一样亮
    pub fn set_encoded_premultiplied(&self, gpu: &Gpu, texture: wgpu::Texture) {
        set_for_id(self.id, gpu, texture, Colors::EncodedPremultiplied);
    }

    /// 下一帧用 `source` 的内容放在 `origin`（物理像素）：渲染线程画下一帧之前把它复制进登记的纹理（格式要一样），
    /// 和那一帧一起提交（见模块的说明）。盖满整张的复制来了，之前还没做的都不用做了；`keep` 在复制做完（GPU 上）
    /// 或者不用做了以后放掉（源纹理背后的东西，比如别的进程共享过来的表面，要活到那时）。还没有纹理时不复制
    pub fn copy_from(&self, source: wgpu::Texture, origin: [u32; 2], keep: Option<Box<dyn Any + Send>>) {
        let mut entries = entries();
        let Some(entry) = entries.get_mut(&self.id) else { return };
        let covers = origin == [0, 0] && source.width() >= entry.texture.width() && source.height() >= entry.texture.height();
        let dropped = if covers { std::mem::take(&mut entry.copies) } else { Vec::new() };
        entry.copies.push(Copy { source, origin, keep });
        entry.content += 1;
        // 增减净值：避免先减后加瞬时跌到 0 导致渲染线程错过本次复制
        if dropped.is_empty() {
            REGISTRY.pending_copies.fetch_add(1, Ordering::Release);
        } else if dropped.len() > 1 {
            REGISTRY.pending_copies.fetch_sub(dropped.len() - 1, Ordering::Release);
        }
        drop(entries);
        bump_revision();
        drop(dropped);
    }

    /// 纹理的内容变了（原地写过）：下一帧重画用到它的地方，缓存了它的分组作废
    pub fn changed(&self) {
        if let Some(entry) = entries().get_mut(&self.id) {
            entry.content += 1;
        }
        REGISTRY.revision.fetch_add(1, Ordering::AcqRel);
    }
}

impl Drop for ExternalTexture {
    fn drop(&mut self) {
        let mut entries = entries();
        let removed = entries.remove(&self.id);
        let discarded = removed.as_ref().map_or(0, |entry| entry.copies.len());
        if discarded > 0 {
            REGISTRY.pending_copies.fetch_sub(discarded, Ordering::Release);
        }
        drop(entries);
        bump_revision();
        drop(removed);
    }
}

/// 显示列表用到的外部纹理（按第一次出现的顺序，不重复）
pub(crate) fn used_ids(quad_effects: &[crate::QuadEffect]) -> Vec<u32> {
    let mut ids = Vec::new();
    for effect in quad_effects {
        if let crate::QuadEffect::Image { texture, .. } = *effect
            && texture >= scene::EXTERNAL_TEXTURE_BASE
            && !ids.contains(&texture)
        {
            ids.push(texture);
        }
    }
    ids
}

/// 渲染线程这一帧之前：这一帧要画的外部纹理（`used`）要复制进来的编进 `commands`（在画之前）。
/// 只管自己要画的：别的窗口的渲染器拿走复制、晚一步提交时，画它的窗口会读到上一帧的内容。没有人画的先攒着，整张覆盖的复制会替掉前面的。
/// `copy_pass`：共用内存的设备上有（第一次用到时才建），源能采样、目标能当渲染目标时用它画一遍。返回复制做完以前要留着的东西：提交以后交给 [`release_after`]
pub(crate) fn encode_copies(gpu: &Gpu, commands: &mut wgpu::CommandEncoder, used: &[u32], mut copy_pass: Option<&mut Option<CopyPass>>) -> Vec<Box<dyn Any + Send>> {
    if used.is_empty() || REGISTRY.pending_copies.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut keep = Vec::new();
    let mut entries = entries();
    let mut drained = 0usize;
    for (_, entry) in entries.iter_mut().filter(|(id, e)| used.contains(id) && e.device == gpu.id() && !e.copies.is_empty()) {
        let copies = std::mem::take(&mut entry.copies);
        drained += copies.len();
        for copy in copies {
            let [x, y] = copy.origin;
            let width = copy.source.width().min(entry.texture.width().saturating_sub(x));
            let height = copy.source.height().min(entry.texture.height().saturating_sub(y));
            let drawable = copy.source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
                && !copy.source.format().is_srgb()
                && entry.texture.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
            if width > 0 && height > 0 && copy.source.format().remove_srgb_suffix() == entry.texture.format().remove_srgb_suffix() {
                if drawable && let Some(slot) = copy_pass.as_deref_mut() {
                    let pass = slot.get_or_insert_with(|| CopyPass::new(&gpu.device));
                    // 盖满整张时不用读原来的内容
                    let whole = [x, y] == [0, 0] && width == entry.texture.width() && height == entry.texture.height();
                    pass.encode(&gpu.device, commands, &copy.source, [0, 0], &entry.texture, [x, y], [width, height], whole);
                } else {
                    commands.copy_texture_to_texture(
                        copy.source.as_image_copy(),
                        wgpu::TexelCopyTextureInfo { texture: &entry.texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    );
                }
            }
            // 源纹理也留到复制做完
            keep.push(Box::new(copy.source) as Box<dyn Any + Send>);
            keep.extend(copy.keep);
        }
    }
    if drained > 0 {
        REGISTRY.pending_copies.fetch_sub(drained, Ordering::Release);
    }
    keep
}

/// 提交以后：复制做完（GPU 上）时放掉 `keep`
pub(crate) fn release_after(gpu: &Gpu, keep: Vec<Box<dyn Any + Send>>) {
    if !keep.is_empty() {
        gpu.queue.on_submitted_work_done(move || drop(keep));
    }
}

/// 一个渲染器上次对到的状态
#[derive(Default)]
pub(crate) struct Seen {
    revision: u64,
    /// 编号 -> (换纹理的次数, 内容的次数)
    entries: HashMap<u32, (u64, u64)>,
}

/// 把登记表对到渲染器的图片资源上：换了的纹理重建绑定组，撤销的拿掉。
/// 内容变过或被撤销的外部纹理编号追加到 `changed_ids`，有任意变化时返回真（有图片的分组缓存要作废）
pub(crate) fn sync(images: &mut Images, gpu: &Gpu, seen: &mut Seen, changed_ids: &mut Vec<u32>) -> bool {
    let revision = external_revision();
    if revision == seen.revision {
        return false;
    }
    seen.revision = revision;
    let entries = entries();
    let mut changed = false;
    seen.entries.retain(|id, _| {
        let keep = entries.get(id).is_some_and(|e| e.device == gpu.id());
        if !keep {
            images.remove_external(*id);
            changed_ids.push(*id);
            changed = true;
        }
        keep
    });
    for (&id, entry) in entries.iter() {
        if entry.device != gpu.id() {
            continue;
        }
        let state = (entry.replaced, entry.content);
        match seen.entries.get(&id) {
            Some(&old) if old == state => {}
            Some(&(replaced, _)) if replaced == entry.replaced => {
                seen.entries.insert(id, state);
                changed_ids.push(id);
                changed = true;
            }
            _ => {
                images.set_external(&gpu.device, &gpu.queue, id, &entry.texture, entry.colors);
                seen.entries.insert(id, state);
                changed_ids.push(id);
                changed = true;
            }
        }
    }
    changed
}
