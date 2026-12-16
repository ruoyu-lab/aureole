//! 主网格、贴图、虚拟页和常驻层次共用上传额度。只在取得、归还额度时加锁，
//! 不带着调度锁创建 GPU 对象。不同线程拿到的额度不会重叠。
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Usage {
    reserved: u64,
    uploaded: u64,
    jobs: u32,
}

#[derive(Default)]
pub(crate) struct FrameUploads {
    limit: u64,
    job_limit: u32,
    usage: Mutex<Usage>,
}

#[derive(Default)]
pub(crate) struct UploadSchedule {
    stamp: Option<(u64, Duration)>,
    frame: Arc<FrameUploads>,
}

impl UploadSchedule {
    pub fn begin(&mut self, stamp: Option<(u64, Duration)>, limit: u64, job_limit: u32) -> Arc<FrameUploads> {
        if stamp.is_none() || stamp != self.stamp {
            self.stamp = stamp;
            let next = FrameUploads {
                limit,
                job_limit,
                usage: Mutex::default(),
            };
            if let Some(frame) = Arc::get_mut(&mut self.frame) {
                *frame = next;
            } else {
                self.frame = Arc::new(next);
            }
        }
        self.frame.clone()
    }

    pub fn jobs(&self) -> u32 {
        crate::lock(&self.frame.usage).jobs
    }
    pub fn uploaded(&self) -> u64 {
        crate::lock(&self.frame.usage).uploaded
    }
}

pub(crate) struct Grant<'a> {
    frame: &'a FrameUploads,
    pub bytes: u64,
    pub first: bool,
    used: u64,
}

impl FrameUploads {
    /// 仅首次创建资源时计数，跨帧续传不占新任务的名额。
    pub fn try_start(&self) -> bool {
        let mut usage = crate::lock(&self.usage);
        if self.job_limit != 0 && usage.jobs >= self.job_limit {
            return false;
        }
        usage.jobs += 1;
        true
    }
    pub fn claim(&self, max: u64) -> Grant<'_> {
        let mut usage = crate::lock(&self.usage);
        let occupied = usage.uploaded.saturating_add(usage.reserved);
        let bytes = if self.limit == 0 {
            max
        } else {
            max.min(self.limit.saturating_sub(occupied))
        };
        if self.limit != 0 {
            usage.reserved += bytes;
        }
        Grant {
            frame: self,
            bytes,
            first: occupied == 0,
            used: 0,
        }
    }
}

impl Grant<'_> {
    pub fn finish(mut self, used: u64) {
        self.used = used;
    }
}

impl Drop for Grant<'_> {
    fn drop(&mut self) {
        let mut usage = crate::lock(&self.frame.usage);
        if self.frame.limit != 0 {
            usage.reserved -= self.bytes;
        }
        usage.uploaded = usage.uploaded.saturating_add(self.used);
    }
}
