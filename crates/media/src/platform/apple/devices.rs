//! Core Audio 输出端点。设备编号可能被复用，选择时用 UID 再匹配一次。

use std::ptr::{self, NonNull};

use objc2_audio_toolbox::{AudioUnit, AudioUnitSetProperty, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyStreams, kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFRetained, CFString};

use super::{property, status_text};
use crate::{AudioDevice, MediaError};

fn string(id: AudioObjectID, selector: u32) -> Option<String> {
    let ptr = property::<*mut CFString>(id, selector, kAudioObjectPropertyScopeGlobal)?;
    // SAFETY: 只查询返回 CFStringRef 的名称和 UID，Core Audio 把 +1 引用交给调用者。
    let text = unsafe { CFRetained::from_raw(NonNull::new(ptr)?) };
    Some(text.to_string())
}

fn size(id: AudioObjectID, address: &AudioObjectPropertyAddress) -> Option<u32> {
    let mut len = 0;
    // SAFETY: 输出指针指向本地变量，不传限定数据。
    let status = unsafe { AudioObjectGetPropertyDataSize(id, NonNull::from(address), 0, ptr::null(), NonNull::from(&mut len)) };
    (status == 0).then_some(len)
}

fn outputs() -> Result<Vec<AudioObjectID>, MediaError> {
    let system = kAudioObjectSystemObject as AudioObjectID;
    let devices = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDevices,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut bytes = size(system, &devices).ok_or_else(|| MediaError::AudioDevice("无法枚举声音设备".into()))?;
    let mut ids = vec![0u32; bytes as usize / size_of::<AudioObjectID>()];
    if ids.is_empty() {
        return Ok(ids);
    }
    bytes = size_of_val(ids.as_slice()) as u32;
    // SAFETY: 传入的缓冲区长度为实际分配的字节数，设备列表在两次查询间变动时由系统报告。
    let status = unsafe {
        AudioObjectGetPropertyData(system, NonNull::from(&devices), 0, ptr::null(), NonNull::from(&mut bytes), NonNull::from(&mut ids[0]).cast())
    };
    if status != 0 {
        return Err(MediaError::AudioDevice(status_text(status).into()));
    }
    ids.truncate(bytes as usize / size_of::<AudioObjectID>());
    let streams = AudioObjectPropertyAddress { mSelector: kAudioDevicePropertyStreams, mScope: kAudioObjectPropertyScopeOutput, ..devices };
    ids.retain(|&id| size(id, &streams).is_some_and(|n| n > 0));
    Ok(ids)
}

pub(crate) fn devices() -> Result<Vec<AudioDevice>, MediaError> {
    Ok(outputs()?.into_iter().filter_map(|id| Some(AudioDevice {
        id: string(id, kAudioDevicePropertyDeviceUID)?,
        name: string(id, kAudioObjectPropertyName)?,
    })).collect())
}

pub(super) fn resolve(device: &AudioDevice) -> Result<AudioObjectID, MediaError> {
    outputs()?.into_iter().find(|&id| string(id, kAudioDevicePropertyDeviceUID).as_deref() == Some(device.id()))
        .ok_or_else(|| MediaError::AudioDevice("设备已断开".into()))
}

pub(super) fn bind(unit: AudioUnit, id: AudioObjectID) -> Result<(), MediaError> {
    // SAFETY: 初始化 HAL 单元前设置设备，系统复制栈上的设备编号。
    let result = unsafe {
        AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, ptr::from_ref(&id).cast(), size_of_val(&id) as u32)
    };
    if result == 0 { Ok(()) } else { Err(MediaError::AudioDevice(status_text(result).into())) }
}
