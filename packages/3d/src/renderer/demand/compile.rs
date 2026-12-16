//! 编译任务只持有不可变的设备句柄与源码。所有视口共享有界队列，每个视口最多一项在途。
//! 视口销毁、设备更换或源码失效时丢弃接收端。后台不获取场景锁，也不等待绘制线程。

use std::sync::{Arc, Mutex, mpsc};

use crate::renderer::worker::{self, Submission};

use super::{PbrKey, PbrPipelines, ShaderFailure, build_pbr_shader_source, catching, create_pbr_pipeline, wgpu};
use crate::renderer::shaders::PbrOutputMode;

struct Request {
    device: wgpu::Device,
    layout: wgpu::PipelineLayout,
    module: Option<wgpu::ShaderModule>,
    source: Option<Arc<str>>,
    samples: u32,
    depth: wgpu::TextureFormat,
    key: PbrKey,
}

type Compiled = Result<(wgpu::ShaderModule, wgpu::RenderPipeline), String>;

impl Request {
    fn build(self) -> Compiled {
        let key = self.key;
        let module = match self.module {
            Some(module) => module,
            None => {
                let (source, _) = build_pbr_shader_source(self.source.as_deref(), key.extended(), key.output_mode);
                catching(&self.device, || self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("scene3d.pbr_variant"), source: wgpu::ShaderSource::Wgsl(source.into()),
                }))?
            }
        };
        let pipeline = catching(&self.device, || {
            create_pbr_pipeline(&self.device, &self.layout, &module, self.samples, self.depth, key)
        })?;
        Ok((module, pipeline))
    }
}

pub(super) struct Ticket {
    key: PbrKey,
    result: mpsc::Receiver<Compiled>,
    request: Arc<Mutex<Option<Request>>>,
}

impl Ticket {
    // 若刚好在任务仍排队时就要画，直接接手，不能因其他窗口的预热而等待。
    fn finish(self) -> Option<Compiled> {
        let local = self.request.lock().unwrap().take();
        match local {
            Some(request) => Some(request.build()),
            None => self.result.recv().ok(),
        }
    }
}

impl PbrKey {
    fn extended(self) -> bool {
        self.ext_group || self.output_mode.motion()
    }
}

impl PbrPipelines {
    fn request(&self, device: &wgpu::Device, key: PbrKey) -> Option<Request> {
        let extended = key.extended();
        let layout = if matches!(key.output_mode, PbrOutputMode::Layers(_)) {
            self.layered_layouts[usize::from(extended)].as_ref()?
        } else if matches!(key.output_mode, PbrOutputMode::Glass { .. }) {
            self.glass_layouts[usize::from(extended)].as_ref()?
        } else if extended {
            self.ext_layout.as_ref()?
        } else {
            &self.layout
        };
        let variant = (extended, key.output_mode);
        let (module, source) = match key.shader {
            Some((id, version)) => {
                let custom = self.custom.get(&id).filter(|c| !c.failed && c.version == version)?;
                (custom.modules.get(&variant), Some(custom.source.clone()))
            }
            None if !extended && key.output_mode == PbrOutputMode::Standard => (Some(&self.shader), None),
            None => (self.std_variant_shaders.get(&variant), None),
        };
        Some(Request {
            device: device.clone(), layout: layout.clone(), module: module.cloned(), source,
            samples: self.sample_count, depth: self.depth_format, key,
        })
    }

    fn publish(&mut self, device: &wgpu::Device, key: PbrKey, result: Compiled) -> Option<ShaderFailure> {
        let (module, pipeline) = match result {
            Ok(pair) => pair,
            Err(message) if key.shader.is_some() => return self.fail(device, key, message),
            Err(message) => panic!("内置材质管线创建失败 {key:?} {message}"),
        };
        let variant = (key.extended(), key.output_mode);
        if let Some((id, version)) = key.shader {
            let custom = self.custom.get_mut(&id).filter(|c| !c.failed && c.version == version)?;
            custom.modules.entry(variant).or_insert(module);
        } else if variant != (false, PbrOutputMode::Standard) {
            self.std_variant_shaders.entry(variant).or_insert(module);
        }
        self.variants.insert(key, pipeline);
        None
    }

    /// 绘制请求只在首次使用还未预热好的变体时同步保证正确性。
    pub(crate) fn ensure(&mut self, device: &wgpu::Device, key: PbrKey) -> Option<ShaderFailure> {
        if self.variants.contains_key(&key) {
            return None;
        }
        if let Some(ticket) = self.ticket.take_if(|t| t.key == key)
            && let Some(result) = ticket.finish()
        {
            return self.publish(device, key, result);
        }
        let result = self.request(device, key)?.build();
        self.publish(device, key, result)
    }

    pub(super) fn discard_stale(&mut self) {
        if let Some(ticket) = &self.ticket
            && let Some((id, version)) = ticket.key.shader
            && self.usable(Some(id)) != Some((id, version))
        {
            self.ticket = None;
        }
    }

    pub(super) fn collect(&mut self, device: &wgpu::Device) -> Option<ShaderFailure> {
        let ticket = self.ticket.as_ref()?;
        let result = match ticket.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.ticket = None;
                return None;
            }
        };
        let key = ticket.key;
        self.ticket = None;
        self.publish(device, key, result)
    }

    // 队列满时留到下一帧。平台无法创建工作线程时按需编译，避免卡住完成状态。
    pub(super) fn submit(&mut self, device: &wgpu::Device, key: PbrKey) -> bool {
        let Some(request) = self.request(device, key) else { return true };
        let (tx, result) = mpsc::channel();
        let request = Arc::new(Mutex::new(Some(request)));
        let weak = Arc::downgrade(&request);
        match worker::submit(move || {
            let Some(slot) = weak.upgrade() else { return };
            let Some(request) = slot.lock().unwrap().take() else { return };
            let _ = tx.send(request.build());
        }) {
            Submission::Queued => self.ticket = Some(Ticket { key, result, request }),
            Submission::Full => return false,
            Submission::Unavailable => {}
        }
        true
    }
}
