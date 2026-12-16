//! The volume of the default devices of Windows (`IAudioEndpointVolume`), which is the mixer of
//! the sound card a container sees.

use super::{CLSCTX_ALL, Com, device, interface};
use std::ffi::c_void;
use windows_sys::core::GUID;

const IID_VOLUME: GUID = GUID::from_u128(0x5CDF2C82_841E_4546_9722_0CF74078229A);

/// The volume of a device as steps of its own size from its lowest level.
pub struct Volume {
    pub channels: u32,
    pub steps: u32,
    /// Hundredths of a decibel: the lowest level and the step.
    pub min: i32,
    pub step: u32,
    pub muted: bool,
    pub levels: [u32; 2],
}

fn endpoint(capture: bool) -> Option<Com> {
    let device = device(capture)?;
    type Activate = unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *const c_void,
        *mut *mut c_void,
    ) -> i32;
    let mut object = std::ptr::null_mut();
    // SAFETY: IMMDevice::Activate.
    let r = unsafe {
        device.method::<Activate>(3)(
            device.0,
            &IID_VOLUME,
            CLSCTX_ALL,
            std::ptr::null(),
            &mut object,
        )
    };
    interface(r, object)
}

/// (lowest, highest, step) in decibels.
fn range(volume: &Com) -> Option<(f32, f32, f32)> {
    type Range = unsafe extern "system" fn(*mut c_void, *mut f32, *mut f32, *mut f32) -> i32;
    let (mut min, mut max, mut step) = (0f32, 0f32, 0f32);
    // SAFETY: IAudioEndpointVolume::GetVolumeRange.
    let r = unsafe { volume.method::<Range>(20)(volume.0, &mut min, &mut max, &mut step) };
    (r >= 0 && max > min).then_some((min, max, if step > 0.0 { step } else { 1.0 }))
}

pub fn get(capture: bool) -> Option<Volume> {
    let volume = endpoint(capture)?;
    let (min, max, step) = range(&volume)?;
    let steps = ((max - min) / step).round() as u32;
    let mut channels = 0u32;
    let mut muted = 0i32;
    // SAFETY: IAudioEndpointVolume::GetChannelCount and GetMute.
    unsafe {
        type Count = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
        type Muted = unsafe extern "system" fn(*mut c_void, *mut i32) -> i32;
        if volume.method::<Count>(5)(volume.0, &mut channels) < 0
            || volume.method::<Muted>(15)(volume.0, &mut muted) < 0
        {
            return None;
        }
    }
    let mut levels = [0; 2];
    for (c, level) in levels.iter_mut().enumerate().take(channels as usize) {
        type Level = unsafe extern "system" fn(*mut c_void, u32, *mut f32) -> i32;
        let mut db = 0f32;
        // SAFETY: IAudioEndpointVolume::GetChannelVolumeLevel of a channel it has.
        if unsafe { volume.method::<Level>(12)(volume.0, c as u32, &mut db) } < 0 {
            return None;
        }
        *level = (((db - min) / step).round().max(0.0) as u32).min(steps);
    }
    Some(Volume {
        channels: channels.min(2),
        steps,
        min: (min * 100.0).round() as i32,
        step: (step * 100.0).round() as u32,
        muted: muted != 0,
        levels,
    })
}

pub fn set_level(capture: bool, channel: u32, level: u32) -> Option<()> {
    let volume = endpoint(capture)?;
    let (min, max, step) = range(&volume)?;
    let db = (min + level as f32 * step).min(max);
    type Set = unsafe extern "system" fn(*mut c_void, u32, f32, *const GUID) -> i32;
    // SAFETY: IAudioEndpointVolume::SetChannelVolumeLevel.
    let r = unsafe { volume.method::<Set>(10)(volume.0, channel, db, std::ptr::null()) };
    (r >= 0).then_some(())
}

pub fn set_mute(capture: bool, muted: bool) -> Option<()> {
    let volume = endpoint(capture)?;
    type Set = unsafe extern "system" fn(*mut c_void, i32, *const GUID) -> i32;
    // SAFETY: IAudioEndpointVolume::SetMute.
    let r = unsafe { volume.method::<Set>(14)(volume.0, muted.into(), std::ptr::null()) };
    (r >= 0).then_some(())
}
