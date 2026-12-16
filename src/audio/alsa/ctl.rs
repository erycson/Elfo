//! The control device of the card (`/dev/snd/controlC0`): what `amixer` and `alsamixer` use,
//! and what `alsa-lib` asks before it opens a PCM device. Its mixer is that of the default
//! Windows devices, as a container given `/dev/snd` has the mixer of the host.

use super::super::server::{host, le};
use super::super::{MIXER, MIXER_MUTE, MIXER_VOLUME};
use super::{CARD_ID, CARD_NAME, pcm_info, put_text};
use crate::mem;
use crate::sys::errno::*;
use crate::{signals, threads};
use std::sync::Mutex;
use std::time::Duration;

/// `_IOC_NR` of the ioctls of type 'U'.
const PVERSION: u64 = 0x00;
const CARD_INFO: u64 = 0x01;
const ELEM_LIST: u64 = 0x10;
const ELEM_INFO: u64 = 0x11;
const ELEM_READ: u64 = 0x12;
const ELEM_WRITE: u64 = 0x13;
const ELEM_LOCK: u64 = 0x14;
const ELEM_UNLOCK: u64 = 0x15;
const SUBSCRIBE_EVENTS: u64 = 0x16;
const TLV_READ: u64 = 0x1a;
const HWDEP_NEXT: u64 = 0x20;
const PCM_NEXT_DEVICE: u64 = 0x30;
const PCM_INFO: u64 = 0x31;
const PCM_PREFER_SUBDEVICE: u64 = 0x32;
const RAWMIDI_NEXT: u64 = 0x40;
const RAWMIDI_INFO: u64 = 0x41;
const RAWMIDI_PREFER_SUBDEVICE: u64 = 0x42;
const UMP_NEXT: u64 = 0x43;
const POWER_STATE: u64 = 0xd1;

const PROTOCOL: u64 = 0x0002_0008;
const MIXER_IFACE: u32 = 2;
const BOOLEAN: u64 = 1;
const INTEGER: u64 = 2;
const EVENT_ELEM: u32 = 0;
const EVENT_MASK_VALUE: u32 = 1;

/// The elements: the switch and the volume of each direction, numbered from 1.
const ELEMENTS: [(&str, bool, bool); 4] = [
    ("Master Playback Switch", false, true),
    ("Master Playback Volume", false, false),
    ("Capture Switch", true, true),
    ("Capture Volume", true, false),
];

/// The volume of a default device of Windows: a level from 0 to `steps` for each channel, each
/// step `step` hundredths of a decibel above `min`.
#[derive(Clone, Copy, PartialEq, Default)]
struct Volume {
    channels: u32,
    steps: u32,
    min: i32,
    step: u32,
    muted: bool,
    levels: [u32; 2],
}

fn volume(capture: bool) -> Option<Volume> {
    let r = host(MIXER, u32::from(capture), &[], &[])?;
    Some(Volume {
        channels: le(&r, 0).clamp(1, 2),
        steps: le(&r, 4),
        min: le(&r, 8) as i32,
        step: le(&r, 12),
        muted: le(&r, 16) != 0,
        levels: [le(&r, 20), le(&r, 24)],
    })
}

/// The elements there are: those of the directions with a device.
fn elements() -> Vec<usize> {
    let found = [volume(false).is_some(), volume(true).is_some()];
    (0..ELEMENTS.len())
        .filter(|&k| found[usize::from(ELEMENTS[k].1)])
        .collect()
}

/// Writes a `struct snd_ctl_elem_id`.
fn put_id(at: u64, element: usize) {
    // SAFETY: the guest's 64 bytes of an element's identification.
    let id = unsafe { mem::slice_mut(at, 64) };
    id.fill(0);
    id[..4].copy_from_slice(&(element as u32 + 1).to_le_bytes());
    id[4..8].copy_from_slice(&MIXER_IFACE.to_le_bytes());
    put_text(&mut id[16..60], ELEMENTS[element].0);
}

/// The element an identification names: by number, or else by name.
fn find(at: u64) -> Option<usize> {
    // SAFETY: the guest's 64 bytes of an element's identification.
    let id = unsafe { mem::slice_mut(at, 64) };
    let number = u32::from_le_bytes(id[..4].try_into().ok()?);
    if number != 0 {
        return ELEMENTS
            .get(number as usize - 1)
            .map(|_| number as usize - 1);
    }
    let name = id[16..60].split(|&b| b == 0).next()?;
    ELEMENTS.iter().position(|e| e.0.as_bytes() == name)
}

#[derive(Default)]
struct Events {
    subscribed: bool,
    /// What the program last knew of each direction.
    seen: [Option<Volume>; 2],
    /// Elements that changed and were not read about.
    queue: Vec<usize>,
}

impl Events {
    /// Queues an event for each element that changed, by this program or any other.
    fn look(&mut self) {
        if !self.subscribed {
            return;
        }
        for capture in [false, true] {
            let now = volume(capture);
            let before = std::mem::replace(&mut self.seen[usize::from(capture)], now);
            let (Some(a), Some(b)) = (before, now) else {
                continue;
            };
            for (k, e) in ELEMENTS.iter().enumerate().filter(|e| e.1.1 == capture) {
                let changed = if e.2 {
                    a.muted != b.muted
                } else {
                    a.levels != b.levels
                };
                if changed && !self.queue.contains(&k) {
                    self.queue.push(k);
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Ctl {
    events: Mutex<Events>,
}

impl Ctl {
    fn events(&self) -> std::sync::MutexGuard<'_, Events> {
        self.events.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn subscribed(&self) -> bool {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subscribed
    }

    pub fn subscribe(&self) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subscribed = true;
    }

    pub fn ready(&self) -> bool {
        let mut events = self.events();
        events.look();
        !events.queue.is_empty()
    }

    /// `read`: `struct snd_ctl_event` of the elements that changed.
    pub fn read(&self, buf: &mut [u8], without_wait: bool) -> i64 {
        const SIZE: usize = 72;
        if buf.len() < SIZE {
            return -EINVAL;
        }
        loop {
            {
                let mut events = self.events();
                if !events.subscribed {
                    return -EBADFD;
                }
                events.look();
                let n = events.queue.len().min(buf.len() / SIZE);
                if n > 0 {
                    let records = buf.as_chunks_mut::<SIZE>().0;
                    for (to, k) in records.iter_mut().zip(events.queue.drain(..n)) {
                        to.fill(0);
                        to[..4].copy_from_slice(&EVENT_ELEM.to_le_bytes());
                        to[4..8].copy_from_slice(&EVENT_MASK_VALUE.to_le_bytes());
                        to[8..12].copy_from_slice(&(k as u32 + 1).to_le_bytes());
                        to[12..16].copy_from_slice(&MIXER_IFACE.to_le_bytes());
                        put_text(&mut to[24..68], ELEMENTS[k].0);
                    }
                    return (n * SIZE) as i64;
                }
            }
            if without_wait {
                return -EAGAIN;
            }
            if signals::delivery() || threads::dying() {
                return -ERESTART;
            }
            signals::sleep_or(Duration::from_millis(50), &[]);
        }
    }

    fn element_list(arg: u64) {
        // SAFETY: `struct snd_ctl_elem_list`: offset, space, used, count and the pointer.
        let (offset, space, ids) = unsafe {
            (
                mem::read(arg, 4),
                mem::read(arg + 4, 4),
                mem::read(arg + 16, 8),
            )
        };
        let all = elements();
        let mut used = 0;
        for &k in all.iter().skip(offset as usize).take(space as usize) {
            put_id(ids + used * 64, k);
            used += 1;
        }
        // SAFETY: the used and count fields.
        unsafe {
            mem::write(arg + 8, 4, used);
            mem::write(arg + 12, 4, all.len() as u64);
        }
    }

    fn element_info(arg: u64) -> Result<(), i64> {
        let k = find(arg).ok_or(-ENOENT)?;
        let (_, capture, switch) = ELEMENTS[k];
        let v = volume(capture).ok_or(-ENOENT)?;
        put_id(arg, k);
        // SAFETY: the rest of `struct snd_ctl_elem_info`.
        let info = unsafe { mem::slice_mut(arg + 64, 208) };
        info.fill(0);
        let (kind, max) = if switch {
            (BOOLEAN, 1)
        } else {
            (INTEGER, u64::from(v.steps))
        };
        // Read and write; the volumes have their scale in decibels.
        let access: u64 = if switch { 0x3 } else { 0x13 };
        for (at, value) in [(0, kind), (4, access), (8, u64::from(v.channels))] {
            info[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
        }
        // The integer range: minimum, maximum and step.
        info[24..32].copy_from_slice(&max.to_le_bytes());
        info[32..40].copy_from_slice(&1u64.to_le_bytes());
        Ok(())
    }

    fn element_read(arg: u64) -> Result<(), i64> {
        let k = find(arg).ok_or(-ENOENT)?;
        let (_, capture, switch) = ELEMENTS[k];
        let v = volume(capture).ok_or(-ENOENT)?;
        put_id(arg, k);
        for c in 0..u64::from(v.channels) {
            let value = if switch {
                u32::from(!v.muted)
            } else {
                v.levels[c as usize]
            };
            // SAFETY: the integer values of `struct snd_ctl_elem_value`, from byte 72.
            unsafe { mem::write(arg + 72 + c * 8, 8, value.into()) };
        }
        Ok(())
    }

    fn element_write(&self, arg: u64) -> Result<i64, i64> {
        let k = find(arg).ok_or(-ENOENT)?;
        let (_, capture, switch) = ELEMENTS[k];
        let v = volume(capture).ok_or(-ENOENT)?;
        // SAFETY: the integer values of `struct snd_ctl_elem_value`, from byte 72.
        let value = |c: u64| unsafe { mem::read(arg + 72 + c * 8, 8) };
        let changed = if switch {
            // Windows has one mute for the device: any channel on leaves it on.
            let muted = (0..u64::from(v.channels)).all(|c| value(c) == 0);
            if muted != v.muted {
                host(MIXER_MUTE, u32::from(capture), &[muted.into()], &[]).ok_or(-EPERM)?;
            }
            muted != v.muted
        } else {
            let mut changed = false;
            for c in 0..v.channels {
                let level = value(c.into());
                if level > u64::from(v.steps) {
                    return Err(-EINVAL);
                }
                if level as u32 != v.levels[c as usize] {
                    let words = [c, level as u32];
                    host(MIXER_VOLUME, u32::from(capture), &words, &[]).ok_or(-EPERM)?;
                    changed = true;
                }
            }
            changed
        };
        Ok(changed.into())
    }

    /// `TLV_READ`: the decibels of a volume.
    fn scale(arg: u64) -> Result<(), i64> {
        // SAFETY: `struct snd_ctl_tlv`: number of the element and length of what follows.
        let (number, length) = unsafe { (mem::read(arg, 4), mem::read(arg + 4, 4)) };
        let k = (number as usize).checked_sub(1).ok_or(-ENOENT)?;
        let &(_, capture, switch) = ELEMENTS.get(k).ok_or(-ENOENT)?;
        if switch {
            return Err(-ENXIO);
        }
        let v = volume(capture).ok_or(-ENOENT)?;
        if length < 16 {
            return Err(-ENOMEM);
        }
        // `SNDRV_CTL_TLVT_DB_SCALE`, 8 bytes: the minimum and the step.
        for (at, word) in [1, 8, v.min as u32, v.step].into_iter().enumerate() {
            // SAFETY: the words after the header, within its length.
            unsafe { mem::write(arg + 8 + at as u64 * 4, 4, word.into()) };
        }
        Ok(())
    }

    fn card_info(arg: u64) {
        // SAFETY: the guest's `struct snd_ctl_card_info`.
        let info = unsafe { mem::slice_mut(arg, 376) };
        info.fill(0);
        put_text(&mut info[8..24], CARD_ID);
        // The driver `alsa-lib` gives `dmix` and `dsnoop` by default, as most sound cards.
        put_text(&mut info[24..40], "USB-Audio");
        put_text(&mut info[40..72], CARD_NAME);
        put_text(&mut info[72..152], CARD_NAME);
        put_text(&mut info[168..248], CARD_NAME);
    }

    pub fn ioctl(&self, nr: u64, arg: u64) -> i64 {
        if arg == 0 {
            return -EFAULT;
        }
        // SAFETY: the guest's integer, by the command.
        let put = |width: usize, v: u64| unsafe { mem::write(arg, width, v) };
        let next = |only: bool| {
            // SAFETY: the guest's `int`: the previous number, -1 to start.
            let previous = unsafe { mem::read(arg, 4) } as i32;
            put(4, if only && previous < 0 { 0 } else { u64::MAX });
        };
        let result = match nr {
            PVERSION => {
                put(4, PROTOCOL);
                Ok(())
            }
            CARD_INFO => {
                Self::card_info(arg);
                Ok(())
            }
            ELEM_LIST => {
                Self::element_list(arg);
                Ok(())
            }
            ELEM_INFO => Self::element_info(arg),
            ELEM_READ => Self::element_read(arg),
            ELEM_WRITE => return self.element_write(arg).unwrap_or_else(|e| e),
            ELEM_LOCK | ELEM_UNLOCK | PCM_PREFER_SUBDEVICE => Ok(()),
            SUBSCRIBE_EVENTS => {
                let mut events = self.events();
                // SAFETY: the guest's `int`: -1 asks, 0 stops, above it subscribes.
                let wanted = unsafe { mem::read(arg, 4) } as i32;
                if wanted < 0 {
                    put(4, events.subscribed.into());
                } else {
                    events.subscribed = wanted > 0;
                    events.queue.clear();
                    events.seen = [None, None];
                    events.look();
                }
                Ok(())
            }
            TLV_READ => Self::scale(arg),
            PCM_NEXT_DEVICE => {
                next(true);
                Ok(())
            }
            RAWMIDI_NEXT => {
                next(super::midi::present());
                Ok(())
            }
            RAWMIDI_INFO => return super::midi::info(arg),
            RAWMIDI_PREFER_SUBDEVICE => {
                // SAFETY: the guest's `int`.
                super::midi::prefer(unsafe { mem::read(arg, 4) } as i32);
                Ok(())
            }
            HWDEP_NEXT | UMP_NEXT => {
                next(false);
                Ok(())
            }
            PCM_INFO => {
                // SAFETY: device, subdevice and stream of `struct snd_pcm_info`.
                let (device, stream) = unsafe { (mem::read(arg, 4), mem::read(arg + 8, 4)) };
                if device != 0 || stream > 1 {
                    Err(-ENOENT)
                } else {
                    pcm_info(arg, stream == 1);
                    Ok(())
                }
            }
            POWER_STATE => {
                put(4, 0);
                Ok(())
            }
            _ => Err(-ENOTTY),
        };
        result.map_or_else(|e| e, |()| 0)
    }
}
