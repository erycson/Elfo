//! The side of `elfo.exe`: reads the controllers (XInput, or their HID reports) and writes what
//! changed to the pipe of each open device, closing it when the controller is unplugged.
//! `ELFO_GAMEPAD_TEST` stands made-up controllers in for them: `1` for one that stays, or the
//! path of a file whose content is the mask of those plugged in: bits 0 to 3 XInput users, bit 4
//! a HID joystick, bit 5 a DualSense, with bit 6 while a finger presses its touchpad.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Pipes::{PIPE_NOWAIT, SetNamedPipeHandleState};

use super::ff::{self, Effect, Force, Phase};
use super::joy::Joystick;
use super::usage::{self, Control};
use super::{
    Desc, EV_ABS, EV_KEY, EV_MSC, EV_SYN, MSC_SCAN, MSC_TIMESTAMP, Pad, SLOTS, State, hid,
};
use crate::sys::errno::{EINVAL, ENODEV, ENOSPC};

const EACCES: i64 = 13;
/// `FILE_PIPE_CONNECTED_STATE`.
const CONNECTED: u32 = 3;

/// How often the controllers are read.
const PERIOD: Duration = Duration::from_millis(4);
const USERS: u32 = 4;

/// The bit of the made-up HID joystick in the mask of made-up controllers.
const MADE_UP_HID: u32 = 1 << 4;
/// The bits of the made-up DualSense and of the finger on it.
const MADE_UP_DUALSENSE: u32 = 1 << 5;
const MADE_UP_FINGER: u32 = 1 << 6;

/// The multitouch codes.
const ABS_MT_SLOT: u16 = 0x2f;
const SYN_DROPPED: u16 = 3;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

/// Where a controller's state comes from.
#[derive(Clone)]
enum Source {
    XInput(u32),
    Hid(Arc<hid::Device>, hid::Part),
    MadeUp,
}

impl Source {
    fn same(&self, other: &Source) -> bool {
        match (self, other) {
            (Source::XInput(a), Source::XInput(b)) => a == b,
            (Source::Hid(a, p), Source::Hid(b, q)) => Arc::ptr_eq(a, b) && p == q,
            (Source::MadeUp, Source::MadeUp) => true,
            _ => false,
        }
    }

    fn desc(&self) -> Desc {
        match self {
            Source::XInput(_) => Desc::xbox(),
            Source::Hid(d, part) => d.desc(*part).clone(),
            Source::MadeUp => made_up_stick().0,
        }
    }

    /// What it holds; `None` once unplugged.
    fn state(&self, desc: &Desc) -> Option<State> {
        match self {
            Source::XInput(user) => read(*user).map(|pad| desc.xbox_state(&pad)),
            Source::Hid(d, part) => d.state(*part),
            Source::MadeUp => made_up()
                .is_some_and(|mask| mask & MADE_UP_HID != 0)
                .then(|| made_up_stick().1),
        }
    }

    /// For a sensor or touchpad, its reports after the first `seen`.
    fn frames(&self, seen: u64) -> Option<(Vec<State>, u64)> {
        match self {
            Source::Hid(d, part) => d.frames(*part, seen),
            _ => None,
        }
    }

    fn count(&self) -> u64 {
        match self {
            Source::Hid(d, part) => d.count(*part).unwrap_or(0),
            _ => 0,
        }
    }
}

/// The made-up DualSense, while its bit is set.
fn made_up_dualsense() -> Option<Arc<hid::Device>> {
    static PAD: Mutex<Option<Arc<hid::Device>>> = Mutex::new(None);
    fn finger() -> Option<bool> {
        made_up()
            .filter(|m| m & MADE_UP_DUALSENSE != 0)
            .map(|m| m & MADE_UP_FINGER != 0)
    }
    finger()?;
    let mut pad = PAD.lock().unwrap_or_else(|e| e.into_inner());
    if pad
        .as_ref()
        .is_none_or(|p| p.state(hid::Part::Pad).is_none())
    {
        *pad = Some(hid::made_up_dualsense(finger));
    }
    pad.clone()
}

/// A joystick with 18 buttons, a stick, a slider and a hat: the first button held, the stick to
/// the right, the slider at its end and the hat up and right.
fn made_up_stick() -> (Desc, State) {
    let value = |usage, max| {
        let control = Control {
            page: usage::DESKTOP,
            usage,
        };
        (control, 0, max)
    };
    let (desc, _) = usage::map(&usage::Device {
        name: "Elfo Stick".into(),
        bus: 3,
        vendor: 0x1234,
        product: 0x5678,
        version: 0x0111,
        application: usage::JOYSTICK,
        buttons: (1..=18)
            .map(|usage| Control {
                page: usage::BUTTON,
                usage,
            })
            .collect(),
        values: vec![
            value(0x30, 1023),
            value(0x31, 1023),
            value(0x36, 255),
            value(usage::HAT, 7),
        ],
    });
    let state = State {
        keys: 1,
        axes: vec![1023, 511, 255, 1, -1],
        ..State::default()
    };
    (desc, state)
}

/// The device of an evdev number, and its joydev number if joydev takes it.
#[derive(Clone)]
struct Taken {
    source: Source,
    js: Option<u8>,
}

/// The device of each evdev number. It keeps its numbers while plugged in, as a Linux device
/// does, and a new one takes the lowest that are free.
fn slots() -> Vec<Option<Taken>> {
    static TAKEN: Mutex<Vec<Option<Taken>>> = Mutex::new(Vec::new());
    let mut now: Vec<Source> = (0..USERS)
        .filter(|&u| read(u).is_some())
        .map(Source::XInput)
        .collect();
    let hid = match made_up() {
        Some(mask) => {
            now.extend((mask & MADE_UP_HID != 0).then_some(Source::MadeUp));
            made_up_dualsense().into_iter().collect()
        }
        None => hid::devices(),
    };
    for device in hid {
        now.extend(device.parts().map(|p| Source::Hid(device.clone(), p)));
    }
    let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    taken.resize(SLOTS as usize, None);
    for (number, slot) in taken.iter_mut().enumerate() {
        if slot
            .as_ref()
            .is_some_and(|s| !now.iter().any(|n| n.same(&s.source)))
        {
            *slot = None;
            // The next controller of this number starts with no effects and full gain.
            FORCES.lock().unwrap_or_else(|e| e.into_inner())[number] = Forces::NONE;
        }
    }
    for source in now {
        if taken.iter().flatten().any(|s| s.source.same(&source)) {
            continue;
        }
        // joydev takes neither accelerometers nor touchpads.
        let sensor = matches!(&source, Source::Hid(_, part) if *part != hid::Part::Pad);
        let js = (!sensor)
            .then(|| (0..SLOTS as u8).find(|&n| taken.iter().flatten().all(|s| s.js != Some(n))))
            .flatten();
        if let Some(free) = taken.iter_mut().find(|s| s.is_none()) {
            *free = Some(Taken { source, js });
        }
    }
    taken.clone()
}

/// The device of a node, and its evdev number.
fn source(number: u32, joy: bool) -> Option<(u32, Source)> {
    let slots = slots();
    let slot = if joy {
        slots.iter().position(|t| {
            t.as_ref()
                .is_some_and(|t| t.js.map(u32::from) == Some(number))
        })?
    } else {
        number as usize
    };
    let source = slots.get(slot)?.as_ref()?.source.clone();
    Some((slot as u32, source))
}

/// The files of the LEDs and batteries of the controllers, with the evdev number of each one's
/// gamepad.
fn sysfs_files() -> Vec<(u32, Arc<hid::Device>, super::sysfs::File)> {
    let mut out = Vec::new();
    for (slot, taken) in (0..).zip(slots()) {
        if let Some(Source::Hid(device, hid::Part::Pad)) = taken.map(|t| t.source) {
            for file in device.sysfs(slot) {
                out.push((slot, device.clone(), file));
            }
        }
    }
    out
}

/// Writes `value` to the LED file at `path`.
fn set_led(path: &str, value: &str) -> Result<(), i64> {
    let (input, device, _) = sysfs_files()
        .into_iter()
        .find(|(_, _, f)| f.writable && f.path == path)
        .ok_or(-ENODEV)?;
    let (led, file) = path
        .strip_prefix("leds/")
        .and_then(|p| p.split_once('/'))
        .ok_or(-EINVAL)?;
    let values = value
        .split_whitespace()
        .map(|v| v.parse::<u32>().map(|v| v.min(255) as u8))
        .collect::<Result<Vec<u8>, _>>()
        .map_err(|_| -EINVAL)?;
    let wanted = if file == "multi_intensity" { 3 } else { 1 };
    (values.len() == wanted && device.set_led(input, led, file, &values))
        .then_some(())
        .ok_or(-EINVAL)
}

struct Reader {
    ino: u64,
    slot: u32,
    source: Source,
    desc: Desc,
    /// Set for a `/dev/input/js*` device.
    joy: Option<Joystick>,
    clock: u64,
    pipe: File,
    last: State,
    /// The reports of a sensor already sent.
    seen: u64,
    /// Events did not fit in the pipe: the reader is to be told.
    dropped: bool,
}

static READERS: Mutex<Vec<Reader>> = Mutex::new(Vec::new());
/// An uploaded effect.
struct Held {
    /// The inode of the open device that uploaded it, which alone may change it.
    owner: u64,
    effect: Effect,
    /// When it began to be played, and how many times it is to be.
    playing: Option<(Instant, u32)>,
    /// Its block in a device of the PID class.
    block: Option<u8>,
}

/// The force feedback of one controller: its effects by id and, for pads with two motors, the
/// gain and what the motors were last told.
struct Forces {
    effects: BTreeMap<i16, Held>,
    gain: u16,
    motors: (u16, u16),
}

impl Forces {
    const NONE: Forces = Forces {
        effects: BTreeMap::new(),
        gain: 0xffff,
        motors: (0, 0),
    };

    /// What the motors are to do now; effects that are over stop being played.
    fn level(&mut self, now: Instant) -> (u16, u16) {
        let mut on = Vec::new();
        for held in self.effects.values_mut() {
            let Some((since, count)) = held.playing else {
                continue;
            };
            match held.effect.at(count, now.saturating_duration_since(since)) {
                Phase::On(time) => on.push((&held.effect, time)),
                Phase::Over => held.playing = None,
                Phase::Waiting => {}
            }
        }
        ff::combine(on.into_iter(), self.gain)
    }
}

static FORCES: Mutex<[Forces; SLOTS as usize]> = Mutex::new([Forces::NONE; SLOTS as usize]);

/// Stops and forgets the effects of a device that was closed, as the input core does.
fn release(ino: u64, slot: u32, source: &Source) {
    let pid = match source {
        Source::Hid(d, _) => d.pid(),
        _ => None,
    };
    // The device first, then the table: the order `force` takes them in.
    let mut pid = pid.map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
    let mut forces = FORCES.lock().unwrap_or_else(|e| e.into_inner());
    let forces = &mut forces[slot as usize];
    forces.effects.retain(|_, held| {
        if held.owner != ino {
            return true;
        }
        if let (Some(pid), Some(block)) = (pid.as_mut(), held.block) {
            pid.erase(block);
        }
        false
    });
}

/// The bytes the pipe takes at once; `None` once nothing holds its read end.
fn room(pipe: &File) -> Option<usize> {
    // SAFETY: an open pipe handle and output structures of the sizes given.
    unsafe {
        let mut status: IO_STATUS_BLOCK = std::mem::zeroed();
        let mut info: FILE_PIPE_LOCAL_INFORMATION = std::mem::zeroed();
        let done = NtQueryInformationFile(
            pipe.as_raw_handle() as HANDLE,
            &mut status,
            (&raw mut info).cast(),
            size_of::<FILE_PIPE_LOCAL_INFORMATION>() as u32,
            FilePipeLocalInformation,
        ) >= 0;
        if done && info.NamedPipeState != CONNECTED {
            return None;
        }
        // An empty pipe takes what is written; a waiting read counts against the quota.
        Some(if done && info.ReadDataAvailable > 0 {
            info.WriteQuotaAvailable as usize
        } else {
            usize::MAX
        })
    }
}

/// A force feedback request: 0 or the id of the effect, or a negative errno.
fn force(operation: u32, ino: u64, data: &[u8]) -> Result<i64, i64> {
    let (slot, source) = {
        let readers = READERS.lock().unwrap_or_else(|e| e.into_inner());
        let reader = readers.iter().find(|r| r.ino == ino).ok_or(-ENODEV)?;
        (reader.slot, reader.source.clone())
    };
    let desc = source.desc();
    let pid = match &source {
        Source::Hid(d, _) => d.pid(),
        _ => None,
    };
    let mut pid = pid.map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
    let mut forces = FORCES.lock().unwrap_or_else(|e| e.into_inner());
    let forces = &mut forces[slot as usize];
    let number = |at: usize| {
        data.get(at..at + 4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or(-EINVAL)
    };
    // The effect of an id, which only its owner may touch.
    let owned = |forces: &Forces, id: i16| match forces.effects.get(&id) {
        None => Err(-EINVAL),
        Some(held) if held.owner != ino => Err(-EACCES),
        Some(_) => Ok(()),
    };
    match operation {
        super::UPLOAD => {
            let effect = data
                .first_chunk()
                .and_then(Effect::parse)
                .and_then(|e| e.accepted(desc.ff))
                .ok_or(-EINVAL)?;
            let (id, before) = if effect.id < 0 {
                let id = (0..i16::from(desc.effects))
                    .find(|id| !forces.effects.contains_key(id))
                    .ok_or(-ENOSPC)?;
                (id, None)
            } else {
                owned(forces, effect.id)?;
                let held = &forces.effects[&effect.id];
                let same = held.effect.kind == effect.kind
                    && match (held.effect.force, effect.force) {
                        (
                            Force::Periodic { waveform: a, .. },
                            Force::Periodic { waveform: b, .. },
                        ) => a == b,
                        _ => true,
                    };
                if !same {
                    return Err(-EINVAL);
                }
                (effect.id, held.block)
            };
            let block = match pid.as_mut() {
                Some(pid) => Some(pid.upload(before, &effect)?),
                None => None,
            };
            let playing = forces.effects.get(&id).and_then(|h| h.playing);
            forces.effects.insert(
                id,
                Held {
                    owner: ino,
                    effect,
                    playing,
                    block,
                },
            );
            Ok(id.into())
        }
        super::ERASE => {
            let id = i16::try_from(number(0)?).map_err(|_| -EINVAL)?;
            owned(forces, id)?;
            if let (Some(pid), Some(block)) = (
                pid.as_mut(),
                forces.effects.remove(&id).and_then(|h| h.block),
            ) {
                pid.erase(block);
            }
            Ok(0)
        }
        super::PLAY => {
            let (code, value) = (number(0)? as u16, number(4)?);
            let has = desc.ff & ff::bit(ff::GAIN) != 0;
            if code == ff::GAIN || code == ff::AUTOCENTER {
                if let Ok(level) = u16::try_from(value) {
                    if code == ff::GAIN && has {
                        forces.gain = level;
                        if let Some(pid) = pid.as_mut() {
                            pid.gain(level);
                        }
                    } else if desc.ff & ff::bit(ff::AUTOCENTER) != 0
                        && let Some(pid) = pid.as_mut()
                    {
                        pid.autocenter(level);
                    }
                }
                return Ok(0);
            }
            // An effect of another, or none, is left alone.
            let Ok(id) = i16::try_from(code) else {
                return Ok(0);
            };
            if owned(forces, id).is_ok()
                && let Some(held) = forces.effects.get_mut(&id)
            {
                match (pid.as_mut(), held.block) {
                    (Some(pid), Some(block)) => pid.play(block, value),
                    _ => held.playing = (value > 0).then(|| (Instant::now(), value as u32)),
                }
            }
            Ok(0)
        }
        _ => Err(-EINVAL),
    }
}

/// Strength of the strong motor of the made-up controller, shown as its right trigger.
static MADE_UP: Mutex<u8> = Mutex::new(0);

/// The mask of made-up controllers, when `ELFO_GAMEPAD_TEST` is set.
fn made_up() -> Option<u32> {
    static ON: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    let value = ON
        .get_or_init(|| std::env::var_os("ELFO_GAMEPAD_TEST"))
        .as_ref()?;
    // A program that rewrites the file empties it first, and Windows may refuse the read while it
    // is open for writing:
    static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    Some(if value == "1" {
        1
    } else {
        let read = std::fs::read_to_string(value)
            .ok()
            .and_then(|t| t.trim().parse().ok());
        match read {
            Some(mask) => {
                LAST.store(mask, std::sync::atomic::Ordering::Relaxed);
                mask
            }
            // Empty, or held open by the writer for a moment: not an unplugging.
            None if std::path::Path::new(value).exists() => {
                LAST.load(std::sync::atomic::Ordering::Relaxed)
            }
            None => 0,
        }
    })
}

#[repr(C)]
#[derive(Default)]
struct XState {
    packet: u32,
    pad: Pad,
}

type Get = unsafe extern "system" fn(u32, *mut XState) -> u32;
type Set = unsafe extern "system" fn(u32, *const [u16; 2]) -> u32;

/// XInputGetState and XInputSetState, loaded here so no guest process carries the DLL.
fn xinput() -> Option<(Get, Set)> {
    static API: OnceLock<Option<(Get, Set)>> = OnceLock::new();
    *API.get_or_init(|| {
        let name: Vec<u16> = "xinput1_4.dll\0".encode_utf16().collect();
        // SAFETY: a system DLL and two of its functions, with their documented signatures.
        unsafe {
            let dll = LoadLibraryW(name.as_ptr());
            if dll.is_null() {
                return None;
            }
            let get = GetProcAddress(dll, c"XInputGetState".as_ptr().cast())?;
            let set = GetProcAddress(dll, c"XInputSetState".as_ptr().cast())?;
            Some((
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Get>(get),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Set>(set),
            ))
        }
    })
}

fn read(user: u32) -> Option<Pad> {
    if let Some(mask) = made_up() {
        return (user < USERS && mask & 1 << user != 0).then(|| Pad {
            buttons: 0x1000,
            triggers: [0, *MADE_UP.lock().unwrap_or_else(|e| e.into_inner())],
            sticks: [1000, 0, 0, 0],
        });
    }
    let (get, _) = xinput()?;
    let mut state = XState::default();
    // SAFETY: a valid output structure.
    (unsafe { get(user, &mut state) } == 0).then_some(state.pad)
}

fn vibrate(source: &Source, strong: u16, weak: u16) {
    let user = match source {
        Source::XInput(user) => *user,
        Source::Hid(d, _) => return d.rumble(strong, weak),
        Source::MadeUp => return,
    };
    if made_up().is_some() {
        *MADE_UP.lock().unwrap_or_else(|e| e.into_inner()) = (strong >> 8) as u8;
    } else if let Some((_, set)) = xinput() {
        // SAFETY: XINPUT_VIBRATION is the two motor speeds.
        unsafe { set(user, &[strong, weak]) };
    }
}

fn event(out: &mut Vec<u8>, clock: u64, kind: u16, code: u16, value: i32) {
    let now = crate::sys::clock(clock).unwrap_or_default();
    out.extend((now.as_secs() as i64).to_le_bytes());
    out.extend(i64::from(now.subsec_micros()).to_le_bytes());
    out.extend(kind.to_le_bytes());
    out.extend(code.to_le_bytes());
    out.extend(value.to_le_bytes());
}

/// The events that take `from` to `to`, closed by SYN_REPORT; empty if nothing changed.
fn changes(desc: &Desc, from: &State, to: &State, clock: u64) -> Vec<u8> {
    let mut out = Vec::new();
    if desc.stamp && from.stamp != to.stamp {
        event(&mut out, clock, EV_MSC, MSC_TIMESTAMP, to.stamp as i32);
    }
    if desc.slots > 0 {
        // As `input-mt` does, the slot is named only when it is another.
        let mut slot = usize::from(from.slot);
        for (n, (old, new)) in from.contacts.iter().zip(&to.contacts).enumerate() {
            if old == new {
                continue;
            }
            if n != slot {
                event(&mut out, clock, EV_ABS, ABS_MT_SLOT, n as i32);
                slot = n;
            }
            if old.id != new.id {
                event(&mut out, clock, EV_ABS, ABS_MT_TRACKING_ID, new.id);
            }
            if new.id >= 0 {
                for (code, old, new) in [
                    (ABS_MT_POSITION_X, old.x, new.x),
                    (ABS_MT_POSITION_Y, old.y, new.y),
                ] {
                    if old != new {
                        event(&mut out, clock, EV_ABS, code, new);
                    }
                }
            }
        }
    }
    for (n, key) in desc.keys.iter().enumerate() {
        let held = to.held(n);
        if from.held(n) != held {
            if key.scan != 0 {
                event(&mut out, clock, EV_MSC, MSC_SCAN, key.scan as i32);
            }
            event(&mut out, clock, EV_KEY, key.code, held.into());
        }
    }
    for ((old, &new), axis) in from.axes.iter().zip(&to.axes).zip(&desc.axes) {
        // The multitouch axes went above.
        if *old != new && !(desc.slots > 0 && axis.code >= ABS_MT_SLOT) {
            event(&mut out, clock, EV_ABS, axis.code, new);
        }
    }
    if !out.is_empty() {
        event(&mut out, clock, EV_SYN, 0, 0);
    }
    out
}

/// Takes the noise within an axis' `fuzz` out, as the input core does.
fn defuzz(desc: &Desc, from: &State, to: &mut State) {
    for ((&old, new), axis) in from.axes.iter().zip(&mut to.axes).zip(&desc.axes) {
        let (old, value, fuzz) = (i64::from(old), i64::from(*new), i64::from(axis.fuzz));
        let off = (value - old).abs();
        if fuzz == 0 || off >= 2 * fuzz {
            continue;
        }
        *new = if off < fuzz / 2 {
            old
        } else if off < fuzz {
            (old * 3 + value) / 4
        } else {
            (old + value) / 2
        } as i32;
    }
}

/// Feeds the open devices and stops the motors in time.
fn run() {
    loop {
        std::thread::sleep(PERIOD);
        let mut readers = READERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut gone = Vec::new();
        readers.retain_mut(|r| {
            // Unplugged: dropping the pipe tells the reader.
            let Some(mut state) = r.source.state(&r.desc) else {
                gone.push((r.ino, r.slot, r.source.clone()));
                return false;
            };
            let bytes = if let Some((frames, seen)) = r.source.frames(r.seen) {
                r.seen = seen;
                let mut bytes = Vec::new();
                for mut frame in frames {
                    defuzz(&r.desc, &r.last, &mut frame);
                    bytes.extend(changes(&r.desc, &r.last, &frame, r.clock));
                    r.last = frame;
                }
                bytes
            } else {
                let bytes = match &r.joy {
                    Some(joy) => joy.changes(&r.last, &state),
                    None => {
                        defuzz(&r.desc, &r.last, &mut state);
                        changes(&r.desc, &r.last, &state, r.clock)
                    }
                };
                r.last = state;
                bytes
            };
            // A full pipe drops the events, and the next that fit say so: evdev with
            // SYN_DROPPED, joydev by beginning again with the whole state. A closed one ends the
            // reader, which takes its effects with it.
            let open = room(&r.pipe).is_some_and(|room| {
                if bytes.is_empty() && !r.dropped {
                    return true;
                }
                let bytes = match &r.joy {
                    _ if !r.dropped => bytes,
                    Some(joy) => joy.initial(&r.last),
                    None => {
                        let mut out = Vec::new();
                        event(&mut out, r.clock, EV_SYN, SYN_DROPPED, 0);
                        out.extend(bytes);
                        event(&mut out, r.clock, EV_SYN, 0, 0);
                        out
                    }
                };
                r.dropped = room < bytes.len();
                r.dropped || r.pipe.write(&bytes).is_ok()
            });
            if !open {
                gone.push((r.ino, r.slot, r.source.clone()));
            }
            open
        });
        drop(readers);
        for (ino, slot, source) in gone {
            release(ino, slot, &source);
        }
        let now = Instant::now();
        let changed: Vec<(u32, (u16, u16))> = FORCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
            .enumerate()
            .filter_map(|(slot, forces)| {
                let level = forces.level(now);
                (std::mem::replace(&mut forces.motors, level) != level)
                    .then_some((slot as u32, level))
            })
            .collect();
        for (slot, (strong, weak)) in changed {
            if let Some((_, source)) = source(slot, false) {
                vibrate(&source, strong, weak);
            }
        }
    }
}

/// A request of a guest process. `give` duplicates a handle into it.
pub fn request(
    data: &[u8],
    give: &dyn Fn(HANDLE) -> std::io::Result<HANDLE>,
) -> std::io::Result<Vec<u8>> {
    let bad = || std::io::Error::from_raw_os_error(87);
    let (&code, data) = data.split_first().ok_or_else(bad)?;
    let word = |k: usize| {
        data.get(k * 4..k * 4 + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(bad)
    };
    let ino = || Ok::<_, std::io::Error>(u64::from(word(0)?) | u64::from(word(1)?) << 32);
    Ok(match code {
        super::PRESENT => {
            let slots = slots();
            let mask = (0..)
                .zip(&slots)
                .fold(0u32, |mask, (n, t)| mask | u32::from(t.is_some()) << n);
            let mut out = mask.to_le_bytes().to_vec();
            out.extend(
                slots
                    .iter()
                    .map(|t| t.as_ref().and_then(|t| t.js).unwrap_or(0xff)),
            );
            out
        }
        super::DESC => {
            let (_, source) = source(word(0)?, word(1)? != 0).ok_or_else(bad)?;
            source.desc().bytes()
        }
        super::OPEN => {
            let joydev = word(3)? != 0;
            let (slot, source) = source(word(0)?, joydev).ok_or_else(bad)?;
            let ino = u64::from(word(1)?) | u64::from(word(2)?) << 32;
            let desc = source.desc();
            let joy = joydev.then(|| Joystick::new(&desc));
            let seen = source.count();
            let now = source.state(&desc).ok_or_else(bad)?;
            let (mut ours, theirs) = {
                let (read_end, write_end) = crate::hostfs::pipe()?;
                for end in [&read_end, &write_end] {
                    // SAFETY: an end of the pipe made above; neither end waits.
                    unsafe {
                        SetNamedPipeHandleState(
                            end.as_raw_handle() as HANDLE,
                            &PIPE_NOWAIT,
                            std::ptr::null(),
                            std::ptr::null(),
                        )
                    };
                }
                (write_end, give(read_end.as_raw_handle() as HANDLE)?)
            };
            // joydev begins with the state of every button and axis.
            if let Some(joy) = &joy {
                ours.write_all(&joy.initial(&now))?;
            }
            static FEEDER: Once = Once::new();
            FEEDER.call_once(|| {
                std::thread::spawn(run);
            });
            // The made-up controller reports what it holds once it is read.
            let last =
                if made_up().is_some() && matches!(source, Source::XInput(_)) && joy.is_none() {
                    desc.xbox_state(&Pad::default())
                } else {
                    now
                };
            READERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Reader {
                    ino,
                    slot,
                    source,
                    desc,
                    joy,
                    clock: 0,
                    pipe: ours,
                    last,
                    seen,
                    dropped: false,
                });
            (theirs as usize as u64).to_le_bytes().to_vec()
        }
        super::STATE => {
            let (_, source) = source(word(0)?, word(1)? != 0).ok_or_else(bad)?;
            source.state(&source.desc()).ok_or_else(bad)?.bytes()
        }
        super::SYSFS => {
            let mut out = Vec::new();
            for (_, _, f) in sysfs_files() {
                let mode: &str = if f.writable { "w" } else { "r" };
                for field in [f.path.as_str(), &f.text, mode] {
                    out.extend(field.as_bytes());
                    out.push(0);
                }
            }
            out
        }
        super::SET => {
            let mut fields = data.splitn(2, |&b| b == 0);
            let path = std::str::from_utf8(fields.next().unwrap_or_default());
            let value = std::str::from_utf8(fields.next().unwrap_or_default());
            let done = match (path, value) {
                (Ok(path), Ok(value)) => set_led(path, value),
                _ => Err(-EINVAL),
            };
            (done.err().unwrap_or(0) as i32).to_le_bytes().to_vec()
        }
        super::CLOCK => {
            let (ino, clock) = (ino()?, word(2)?);
            let mut readers = READERS.lock().unwrap_or_else(|e| e.into_inner());
            for r in readers.iter_mut().filter(|r| r.ino == ino) {
                r.clock = clock.into();
            }
            Vec::new()
        }
        super::JOY => {
            let ino = ino()?;
            let mut readers = READERS.lock().unwrap_or_else(|e| e.into_inner());
            let joy = readers
                .iter_mut()
                .find(|r| r.ino == ino)
                .and_then(|r| r.joy.as_mut())
                .ok_or_else(bad)?;
            joy.command(data.get(8..).unwrap_or_default())
                .ok_or_else(bad)?
        }
        super::FORCE => {
            let ino = u64::from(word(1)?) | u64::from(word(2)?) << 32;
            let answer = force(word(0)?, ino, data.get(12..).unwrap_or_default());
            (answer.unwrap_or_else(|e| e) as i32).to_le_bytes().to_vec()
        }
        _ => return Err(bad()),
    })
}
