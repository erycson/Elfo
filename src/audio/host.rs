//! The Windows side of the sound: one WASAPI stream in shared mode for each stream of the
//! guest, so Windows mixes, resamples and remixes. It runs outside the AppContainer, in the
//! parent process, and is only given numbers and samples, which it does not interpret.

mod fake;
mod mixer;

use super::midi;
use super::{
    ALSA_STREAM, Access, CAPTURE, CLOSE, INFO, LOOPBACK, MIDI, MIXER, MIXER_MUTE, MIXER_VOLUME,
    OFFER, OPEN, READ, RESET, START, STOP, WRITE,
};
use crate::peer;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex, Once};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows_sys::Win32::System::Com::{
    CLSCTX_ALL, CoCreateInstance, CoIncrementMTAUsage, CoTaskMemFree,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows_sys::core::GUID;

const ENUMERATOR: GUID = GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);
const IID_ENUMERATOR: GUID = GUID::from_u128(0xA95664D2_9614_4F35_A746_DE8DB63617E6);
const IID_CLIENT: GUID = GUID::from_u128(0x1CB9AD4C_DBFA_4C32_B178_C2F568A703B2);
const IID_RENDER: GUID = GUID::from_u128(0xF294ACFC_3146_4483_A7BF_ADDCA7C260E2);
const IID_CAPTURE: GUID = GUID::from_u128(0xC8ADBD64_E71E_48A0_A4DE_185C395CD317);
const IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00AA00389B71);
/// `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | SRC_DEFAULT_QUALITY`: any rate and channels.
const CONVERT: u32 = 0x8800_0000;
/// `AUDCLNT_STREAMFLAGS_LOOPBACK`.
const LOOPBACK_STREAM: u32 = 0x0002_0000;
/// `AUDCLNT_BUFFERFLAGS_SILENT`.
const SILENT: u32 = 2;

/// A COM object: a pointer to a pointer to its table of methods.
struct Com(*mut c_void);

impl Com {
    /// The method at `index` of the table, as a function of type `F`.
    ///
    /// # Safety
    /// `F` must be the signature of that method of the interface this object is.
    unsafe fn method<F: Copy>(&self, index: usize) -> F {
        // SAFETY: a live COM object, whose table has the methods of its interface.
        unsafe {
            let table = *self.0.cast::<*const *const c_void>();
            std::mem::transmute_copy::<*const c_void, F>(&*table.add(index))
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: every interface begins with IUnknown, whose third method releases it.
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = self.method(2);
            release(self.0);
        }
    }
}

/// What a method that returns an interface gave, if it succeeded.
fn interface(result: i32, object: *mut c_void) -> Option<Com> {
    (result >= 0 && !object.is_null()).then(|| Com(object))
}

#[derive(Clone, Copy)]
struct Format {
    capture: bool,
    /// Records what the default output plays.
    loopback: bool,
    rate: u32,
    channels: u32,
    mask: u32,
    frames: u32,
}

impl Format {
    /// `WAVEFORMATEXTENSIBLE` of 32-bit floats.
    fn wave(&self) -> [u8; 40] {
        let align = self.channels as u16 * 4;
        let mut w = [0u8; 40];
        w[..2].copy_from_slice(&0xfffeu16.to_le_bytes());
        w[2..4].copy_from_slice(&(self.channels as u16).to_le_bytes());
        w[4..8].copy_from_slice(&self.rate.to_le_bytes());
        w[8..12].copy_from_slice(&self.rate.saturating_mul(u32::from(align)).to_le_bytes());
        w[12..14].copy_from_slice(&align.to_le_bytes());
        w[14..16].copy_from_slice(&32u16.to_le_bytes());
        w[16..18].copy_from_slice(&22u16.to_le_bytes());
        w[18..20].copy_from_slice(&32u16.to_le_bytes());
        w[20..24].copy_from_slice(&self.mask.to_le_bytes());
        w[24..28].copy_from_slice(&IEEE_FLOAT.data1.to_le_bytes());
        w[28..30].copy_from_slice(&IEEE_FLOAT.data2.to_le_bytes());
        w[30..32].copy_from_slice(&IEEE_FLOAT.data3.to_le_bytes());
        w[32..].copy_from_slice(&IEEE_FLOAT.data4);
        w
    }
}

struct Stream {
    client: Com,
    /// `IAudioRenderClient` or `IAudioCaptureClient`.
    service: Com,
    format: Format,
    frames: u32,
    started: bool,
}

// SAFETY: WASAPI objects of the multithreaded apartment may be used from any of its threads,
// and the streams are only reached under the lock.
unsafe impl Send for Stream {}

/// The default device of Windows for playing or recording.
fn device(capture: bool) -> Option<Com> {
    let mut object = std::ptr::null_mut();
    // SAFETY: the class and interface of the device enumerator.
    let r = unsafe {
        CoCreateInstance(
            &ENUMERATOR,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            &IID_ENUMERATOR,
            &mut object,
        )
    };
    let enumerator = interface(r, object)?;
    type Get = unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> i32;
    let mut device = std::ptr::null_mut();
    // SAFETY: IMMDeviceEnumerator::GetDefaultAudioEndpoint (eRender or eCapture, eConsole).
    let r =
        unsafe { enumerator.method::<Get>(4)(enumerator.0, i32::from(capture), 0, &mut device) };
    interface(r, device)
}

fn open(format: Format) -> Option<Stream> {
    let device = device(format.capture && !format.loopback)?;
    type Activate = unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *const c_void,
        *mut *mut c_void,
    ) -> i32;
    let mut client = std::ptr::null_mut();
    // SAFETY: IMMDevice::Activate.
    let r = unsafe {
        device.method::<Activate>(3)(
            device.0,
            &IID_CLIENT,
            CLSCTX_ALL,
            std::ptr::null(),
            &mut client,
        )
    };
    let client = interface(r, client)?;
    type Initialize =
        unsafe extern "system" fn(*mut c_void, i32, u32, i64, i64, *const u8, *const GUID) -> i32;
    let wave = format.wave();
    let duration = i64::from(format.frames) * 10_000_000 / i64::from(format.rate.max(1));
    // SAFETY: IAudioClient::Initialize in shared mode with the format above.
    let r = unsafe {
        client.method::<Initialize>(3)(
            client.0,
            0,
            if format.loopback {
                CONVERT | LOOPBACK_STREAM
            } else {
                CONVERT
            },
            duration,
            0,
            wave.as_ptr(),
            std::ptr::null(),
        )
    };
    if r < 0 {
        return None;
    }
    let mut frames = 0u32;
    // SAFETY: IAudioClient::GetBufferSize.
    let r = unsafe {
        client.method::<unsafe extern "system" fn(*mut c_void, *mut u32) -> i32>(4)(
            client.0,
            &mut frames,
        )
    };
    if r < 0 {
        return None;
    }
    type Service = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
    let iid = if format.capture {
        &IID_CAPTURE
    } else {
        &IID_RENDER
    };
    let mut service = std::ptr::null_mut();
    // SAFETY: IAudioClient::GetService.
    let r = unsafe { client.method::<Service>(14)(client.0, iid, &mut service) };
    let service = interface(r, service)?;
    Some(Stream {
        client,
        service,
        format,
        frames,
        started: false,
    })
}

type Plain = unsafe extern "system" fn(*mut c_void) -> i32;

impl Stream {
    /// `IAudioClient::Start`, `Stop` or `Reset`.
    fn control(&mut self, method: usize) -> bool {
        // SAFETY: those three methods take nothing but the object.
        unsafe { self.client.method::<Plain>(method)(self.client.0) >= 0 }
    }

    /// Frames waiting to be played.
    fn padding(&self) -> Option<u32> {
        let mut n = 0u32;
        // SAFETY: IAudioClient::GetCurrentPadding.
        let r = unsafe {
            self.client
                .method::<unsafe extern "system" fn(*mut c_void, *mut u32) -> i32>(6)(
                self.client.0,
                &mut n,
            )
        };
        (r >= 0).then_some(n)
    }

    /// Appends the frames that fit; how many, and how many then wait to be played.
    fn write(&mut self, samples: &[u8]) -> Option<(u32, u32)> {
        let size = self.format.channels as usize * 4;
        let padding = self.padding()?;
        let n = (samples.len() / size).min(self.frames.saturating_sub(padding) as usize) as u32;
        if n == 0 {
            return Some((0, padding));
        }
        type Buffer = unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> i32;
        type Release = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
        let mut to = std::ptr::null_mut();
        // SAFETY: IAudioRenderClient::GetBuffer and ReleaseBuffer: a buffer of `n` frames.
        unsafe {
            if self.service.method::<Buffer>(3)(self.service.0, n, &mut to) < 0 {
                return None;
            }
            std::ptr::copy_nonoverlapping(samples.as_ptr(), to, n as usize * size);
            if self.service.method::<Release>(4)(self.service.0, n, 0) < 0 {
                return None;
            }
        }
        Some((n, padding + n))
    }

    /// What was recorded since the last time.
    fn read(&mut self, out: &mut Vec<u8>) -> Option<()> {
        let size = self.format.channels as usize * 4;
        type Buffer = unsafe extern "system" fn(
            *mut c_void,
            *mut *const u8,
            *mut u32,
            *mut u32,
            *mut u64,
            *mut u64,
        ) -> i32;
        type Release = unsafe extern "system" fn(*mut c_void, u32) -> i32;
        type Next = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
        loop {
            let (mut from, mut frames, mut flags, mut next) = (std::ptr::null(), 0, 0, 0u32);
            // SAFETY: IAudioCaptureClient::GetNextPacketSize, GetBuffer and ReleaseBuffer: the
            // buffer holds `frames` frames until released.
            unsafe {
                if self.service.method::<Next>(5)(self.service.0, &mut next) < 0 {
                    return None;
                }
                if next == 0 {
                    return Some(());
                }
                let r = self.service.method::<Buffer>(3)(
                    self.service.0,
                    &mut from,
                    &mut frames,
                    &mut flags,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if r < 0 {
                    return None;
                }
                let bytes = frames as usize * size;
                if flags & SILENT != 0 || from.is_null() {
                    out.resize(out.len() + bytes, 0);
                } else {
                    out.extend_from_slice(std::slice::from_raw_parts(from, bytes));
                }
                if self.service.method::<Release>(4)(self.service.0, frames) < 0 {
                    return None;
                }
            }
        }
    }
}

static STREAMS: LazyLock<Mutex<HashMap<u32, Stream>>> = LazyLock::new(Mutex::default);

/// The mixing rate and channel count of the default output, what the guest is told it has.
fn mix_format() -> Option<(u32, u32)> {
    let device = device(false)?;
    type Activate = unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *const c_void,
        *mut *mut c_void,
    ) -> i32;
    let mut client = std::ptr::null_mut();
    // SAFETY: IMMDevice::Activate.
    let r = unsafe {
        device.method::<Activate>(3)(
            device.0,
            &IID_CLIENT,
            CLSCTX_ALL,
            std::ptr::null(),
            &mut client,
        )
    };
    let client = interface(r, client)?;
    let mut wave: *mut u8 = std::ptr::null_mut();
    // SAFETY: IAudioClient::GetMixFormat returns a WAVEFORMATEX the caller frees.
    unsafe {
        let get: unsafe extern "system" fn(*mut c_void, *mut *mut u8) -> i32 = client.method(8);
        if get(client.0, &mut wave) < 0 || wave.is_null() {
            return None;
        }
        let channels = u16::from_le_bytes([*wave.add(2), *wave.add(3)]);
        let rate = wave.add(4).cast::<u32>().read_unaligned();
        CoTaskMemFree(wave.cast());
        Some((rate, u32::from(channels)))
    }
}

/// Keeps COM's multithreaded apartment for the whole process: the broker's threads that serve
/// these requests then need nothing of their own.
fn prepare() {
    static READY: Once = Once::new();
    READY.call_once(|| {
        let mut cookie = std::ptr::null_mut();
        // SAFETY: a valid output; the cookie is never given back.
        unsafe { CoIncrementMTAUsage(&mut cookie) };
    });
}

/// A request about sound of the process `caller` of a container that has `access`: the
/// operation, the stream and its arguments. The reply begins with 1 on success.
pub fn request(data: &[u8], access: Access, caller: u32) -> Vec<u8> {
    prepare();
    if data.first() != Some(&MIDI)
        && let Some(id) = data.get(1..5)
    {
        watch(u32::from_le_bytes([id[0], id[1], id[2], id[3]]), caller);
    }
    answer(data, access).unwrap_or_else(|| vec![0])
}

/// A request of a guest, whose container may or may not have the devices. A stream received
/// from another container is used through that one's process.
pub fn guest(data: &[u8], access: Option<Access>, caller: u32) -> Option<Vec<u8>> {
    let stream = data
        .get(1..5)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .filter(|id| data.first() != Some(&MIDI) && id & ALSA_STREAM != 0);
    if let Some(id) = stream {
        let name = format!("sound-{id:08x}");
        let here = STREAMS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&id)
            || peer::serves(&name);
        if !here {
            let mut asked = caller.to_le_bytes().to_vec();
            asked.extend_from_slice(data);
            if let Ok(reply) = peer::ask(&name, &asked) {
                return Some(reply);
            }
        }
        let access = access?;
        if data.first() == Some(&OFFER) {
            offer(id, &name, access);
            return Some(vec![1]);
        }
        return Some(request(data, access, caller));
    }
    Some(request(data, access?, caller))
}

/// Lets other containers use the stream `id` as this one may.
fn offer(id: u32, name: &str, access: Access) {
    // Its holder may now be in another container: who uses it next is watched.
    OWNERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    peer::serve(name, move |asked| {
        let Some((caller, data)) = asked.split_first_chunk::<4>() else {
            return vec![0];
        };
        if data.get(1..5) != Some(&id.to_le_bytes()) {
            return vec![0];
        }
        if data.first() == Some(&OFFER) {
            return vec![1];
        }
        request(data, access, u32::from_le_bytes(*caller))
    });
}

/// Streams of ALSA devices and the process that last used each: a killed program closes
/// nothing, and a stream left open would keep the microphone on.
static OWNERS: LazyLock<Mutex<HashMap<u32, u32>>> = LazyLock::new(Mutex::default);

fn watch(id: u32, caller: u32) {
    // The streams of the sound server are its own to close.
    if id & ALSA_STREAM == 0 || caller == 0 {
        return;
    }
    OWNERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, caller);
    static REAPER: Once = Once::new();
    REAPER.call_once(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                OWNERS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|id, pid| {
                        let alive = alive(*pid);
                        if !alive {
                            STREAMS.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
                        }
                        alive
                    });
            }
        });
    });
}

fn alive(pid: u32) -> bool {
    // SAFETY: a handle only to wait on, closed right after.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        running
    }
}

fn answer(data: &[u8], access: Access) -> Option<Vec<u8>> {
    let (&op, data) = data.split_first()?;
    if op == MIDI {
        return Some(midi::request(data));
    }
    let word = |k: usize| {
        data.get(k * 4..k * 4 + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let id = word(0)?;
    // The microphone and the volume are only for containers that were given them.
    let records = op == OPEN && word(1)? & CAPTURE != 0;
    if (records || matches!(op, MIXER_VOLUME | MIXER_MUTE)) && access != Access::Record {
        return None;
    }
    if fake::file().is_some() {
        return fake::answer(op, id, &word, data.get(4..).unwrap_or_default());
    }
    match op {
        MIXER => {
            let v = mixer::get(id != 0)?;
            let mut reply = vec![1u8];
            let words = [
                v.channels,
                v.steps,
                v.min as u32,
                v.step,
                u32::from(v.muted),
            ];
            for w in words.into_iter().chain(v.levels) {
                reply.extend_from_slice(&w.to_le_bytes());
            }
            return Some(reply);
        }
        MIXER_VOLUME => return mixer::set_level(id != 0, word(1)?, word(2)?).map(|()| vec![1]),
        MIXER_MUTE => return mixer::set_mute(id != 0, word(1)? != 0).map(|()| vec![1]),
        _ => {}
    }
    if op == INFO {
        let (rate, channels) = mix_format()?;
        let mut reply = vec![1u8];
        reply.extend_from_slice(&rate.to_le_bytes());
        reply.extend_from_slice(&channels.to_le_bytes());
        return Some(reply);
    }
    let mut streams = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    let mut reply = vec![1u8];
    match op {
        OPEN => {
            let format = Format {
                capture: word(1)? & CAPTURE != 0,
                loopback: word(1)? & LOOPBACK != 0,
                rate: word(2)?,
                channels: word(3)?.clamp(1, 32),
                mask: word(4)?,
                frames: word(5)?,
            };
            let mut stream = open(format)?;
            if format.capture {
                stream.control(10).then_some(())?;
                stream.started = true;
            }
            reply.extend_from_slice(&stream.frames.to_le_bytes());
            streams.insert(id, stream);
        }
        WRITE | READ | START | STOP | RESET => {
            let stream = streams.get_mut(&id)?;
            let done = serve(stream, op, data.get(4..).unwrap_or_default(), &mut reply);
            if done.is_none() {
                // The device went away or another became the default: open again on it.
                let started = stream.started;
                let mut new = open(stream.format)?;
                if started {
                    new.control(10);
                    new.started = true;
                }
                *stream = new;
                reply.truncate(1);
                serve(stream, op, data.get(4..).unwrap_or_default(), &mut reply)?;
            }
        }
        CLOSE => {
            streams.remove(&id);
        }
        _ => return None,
    }
    Some(reply)
}

fn serve(stream: &mut Stream, op: u8, samples: &[u8], reply: &mut Vec<u8>) -> Option<()> {
    match op {
        WRITE => {
            let (written, padding) = stream.write(samples)?;
            if written != 0 && !stream.started {
                stream.control(10).then_some(())?;
                stream.started = true;
            }
            reply.extend_from_slice(&written.to_le_bytes());
            reply.extend_from_slice(&padding.to_le_bytes());
        }
        READ => stream.read(reply)?,
        START if !stream.started => {
            stream.control(10).then_some(())?;
            stream.started = true;
        }
        STOP if stream.started => {
            stream.control(11).then_some(())?;
            stream.started = false;
        }
        RESET => {
            // Only a stopped stream can be emptied.
            let started = stream.started;
            if started {
                stream.control(11).then_some(())?;
            }
            stream.control(12).then_some(())?;
            if started {
                stream.control(10).then_some(())?;
            }
        }
        _ => {}
    }
    Some(())
}
