//! The side of `elfo.exe`: reads the controllers with XInput and writes what changed to the
//! pipe of each open device, closing it when the controller is unplugged. `ELFO_GAMEPAD_TEST`
//! stands made-up controllers in for them: `1` for one that stays, or the path of a file whose
//! content is the mask of those plugged in.

use std::fs::File;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Pipes::{PIPE_NOWAIT, SetNamedPipeHandleState};

use super::joy::Joystick;
use super::{AXES, BUTTONS, EV_ABS, EV_KEY, EV_SYN, Pad};

/// How often the controllers are read.
const PERIOD: Duration = Duration::from_millis(4);
const USERS: u32 = 4;

struct Reader {
    ino: u64,
    slot: u32,
    /// Set for a `/dev/input/js*` device.
    joy: Option<Joystick>,
    clock: u64,
    pipe: File,
    last: Pad,
}

static READERS: Mutex<Vec<Reader>> = Mutex::new(Vec::new());
/// Until when each XInput user vibrates.
static RUMBLING: Mutex<[Option<Instant>; 4]> = Mutex::new([None; 4]);
/// Strength of the strong motor of the made-up controller, shown as its right trigger.
static MADE_UP: Mutex<u8> = Mutex::new(0);

/// The mask of made-up controllers, when `ELFO_GAMEPAD_TEST` is set.
fn made_up() -> Option<u32> {
    static ON: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    let value = ON
        .get_or_init(|| std::env::var_os("ELFO_GAMEPAD_TEST"))
        .as_ref()?;
    Some(if value == "1" {
        1
    } else {
        std::fs::read_to_string(value)
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0)
    })
}

#[repr(C)]
#[derive(Default)]
struct State {
    packet: u32,
    pad: Pad,
}

type Get = unsafe extern "system" fn(u32, *mut State) -> u32;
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
    let mut state = State::default();
    // SAFETY: a valid output structure.
    (unsafe { get(user, &mut state) } == 0).then_some(state.pad)
}

/// The controllers plugged in, one bit each. Each keeps its XInput number while connected, as a
/// Linux device keeps its number.
fn connected() -> u32 {
    (0..USERS)
        .filter(|&u| read(u).is_some())
        .fold(0, |mask, u| mask | 1 << u)
}

fn vibrate(user: u32, strong: u16, weak: u16) {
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
fn changes(from: &Pad, to: &Pad, clock: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for (button, key) in BUTTONS {
        let held = to.buttons & button != 0;
        if (from.buttons & button != 0) != held {
            event(&mut out, clock, EV_KEY, key, held.into());
        }
    }
    for ((old, new), axis) in from.axes().into_iter().zip(to.axes()).zip(AXES) {
        if old != new {
            event(&mut out, clock, EV_ABS, axis.0, new);
        }
    }
    if !out.is_empty() {
        event(&mut out, clock, EV_SYN, 0, 0);
    }
    out
}

/// Feeds the open devices and stops the motors in time.
fn run() {
    loop {
        std::thread::sleep(PERIOD);
        let mut readers = READERS.lock().unwrap_or_else(|e| e.into_inner());
        readers.retain_mut(|r| {
            // Unplugged: dropping the pipe tells the reader.
            let Some(pad) = read(r.slot) else {
                return false;
            };
            let bytes = match &r.joy {
                Some(joy) => joy.changes(&r.last, &pad),
                None => changes(&r.last, &pad, r.clock),
            };
            r.last = pad;
            // A full pipe drops the events, as a full evdev buffer does; a closed one ends the
            // reader.
            bytes.is_empty() || r.pipe.write(&bytes).is_ok()
        });
        drop(readers);
        let mut rumbling = RUMBLING.lock().unwrap_or_else(|e| e.into_inner());
        for (user, until) in rumbling.iter_mut().enumerate() {
            if until.is_some_and(|t| t <= Instant::now()) {
                *until = None;
                vibrate(user as u32, 0, 0);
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
        super::PRESENT => connected().to_le_bytes().to_vec(),
        super::OPEN => {
            let slot = word(0)?;
            let ino = u64::from(word(1)?) | u64::from(word(2)?) << 32;
            let joy = (word(3)? != 0).then(Joystick::default);
            let now = read(slot).ok_or_else(bad)?;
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
            let last = if made_up().is_some() && joy.is_none() {
                Pad::default()
            } else {
                now
            };
            READERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Reader {
                    ino,
                    slot,
                    joy,
                    clock: 0,
                    pipe: ours,
                    last,
                });
            (theirs as usize as u64).to_le_bytes().to_vec()
        }
        super::STATE => read(word(0)?).ok_or_else(bad)?.bytes().to_vec(),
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
        super::RUMBLE => {
            let user = word(0)?;
            let (strong, weak, ms) = (word(1)? as u16, word(2)? as u16, word(3)?);
            if user < USERS {
                vibrate(user, strong, weak);
                // Zero milliseconds is until stopped.
                RUMBLING.lock().unwrap_or_else(|e| e.into_inner())[user as usize] =
                    (ms > 0).then(|| Instant::now() + Duration::from_millis(ms.into()));
                // The feeder stops the motors even if every device was closed meanwhile.
            }
            Vec::new()
        }
        _ => return Err(bad()),
    })
}
