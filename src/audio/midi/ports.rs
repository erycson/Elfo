//! The MIDI devices of Windows (`winmm`). An input and an output of one name are one port of
//! the card. In the tests (`ELFO_AUDIO_TEST`) there is one made-up port, which gives back what
//! it is sent and appends it to a file.

use std::ffi::c_void;
use std::io::Write;
use std::sync::mpsc::Sender;

/// A port of the card.
#[derive(Clone, PartialEq)]
pub struct Port {
    pub name: String,
    pub output: Option<u32>,
    pub input: Option<u32>,
}

#[repr(C)]
struct OutCaps {
    ids: [u32; 2],
    name: [u16; 32],
    rest: [u16; 4],
    support: u32,
}

#[repr(C)]
struct InCaps {
    ids: [u32; 2],
    name: [u16; 32],
    support: u32,
}

/// `MIDIHDR`.
#[repr(C)]
struct Header {
    data: *mut u8,
    length: u32,
    recorded: u32,
    user: usize,
    flags: u32,
    next: *mut c_void,
    reserved: usize,
    offset: u32,
    spare: [usize; 8],
}

type Callback = unsafe extern "system" fn(usize, u32, usize, usize, usize);

#[link(name = "winmm")]
unsafe extern "system" {
    fn midiOutGetNumDevs() -> u32;
    fn midiOutGetDevCapsW(id: usize, caps: *mut OutCaps, size: u32) -> u32;
    fn midiOutOpen(out: *mut usize, id: u32, callback: usize, instance: usize, flags: u32) -> u32;
    fn midiOutShortMsg(out: usize, message: u32) -> u32;
    fn midiOutPrepareHeader(out: usize, header: *mut Header, size: u32) -> u32;
    fn midiOutLongMsg(out: usize, header: *mut Header, size: u32) -> u32;
    fn midiOutUnprepareHeader(out: usize, header: *mut Header, size: u32) -> u32;
    fn midiOutReset(out: usize) -> u32;
    fn midiOutClose(out: usize) -> u32;
    fn midiInGetNumDevs() -> u32;
    fn midiInGetDevCapsW(id: usize, caps: *mut InCaps, size: u32) -> u32;
    fn midiInOpen(
        input: *mut usize,
        id: u32,
        callback: Callback,
        instance: usize,
        flags: u32,
    ) -> u32;
    fn midiInPrepareHeader(input: usize, header: *mut Header, size: u32) -> u32;
    fn midiInUnprepareHeader(input: usize, header: *mut Header, size: u32) -> u32;
    fn midiInAddBuffer(input: usize, header: *mut Header, size: u32) -> u32;
    fn midiInStart(input: usize) -> u32;
    fn midiInReset(input: usize) -> u32;
    fn midiInClose(input: usize) -> u32;
}

const CALLBACK_FUNCTION: u32 = 0x0003_0000;
const MIM_DATA: u32 = 0x3c3;
const MIM_LONGDATA: u32 = 0x3c4;
const HEADER: u32 = size_of::<Header>() as u32;

fn fake() -> Option<std::path::PathBuf> {
    std::env::var_os("ELFO_AUDIO_TEST").map(|f| {
        let mut f = f.into_string().unwrap_or_default();
        f.push_str(".midi");
        f.into()
    })
}

fn name(wide: &[u16]) -> String {
    let n = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..n])
}

/// The ports there are.
pub fn list() -> Vec<Port> {
    if fake().is_some() {
        return vec![Port {
            name: "Fake MIDI".into(),
            output: Some(0),
            input: Some(0),
        }];
    }
    let mut ports: Vec<Port> = Vec::new();
    // SAFETY (all of them): the structures are of the sizes given.
    for id in 0..unsafe { midiOutGetNumDevs() } {
        let mut c: OutCaps = unsafe { std::mem::zeroed() };
        if unsafe { midiOutGetDevCapsW(id as usize, &mut c, size_of::<OutCaps>() as u32) } == 0 {
            ports.push(Port {
                name: name(&c.name),
                output: Some(id),
                input: None,
            });
        }
    }
    for id in 0..unsafe { midiInGetNumDevs() } {
        let mut c: InCaps = unsafe { std::mem::zeroed() };
        if unsafe { midiInGetDevCapsW(id as usize, &mut c, size_of::<InCaps>() as u32) } != 0 {
            continue;
        }
        let name = name(&c.name);
        match ports
            .iter_mut()
            .find(|p| p.input.is_none() && p.name == name)
        {
            Some(p) => p.input = Some(id),
            None => ports.push(Port {
                name,
                output: None,
                input: Some(id),
            }),
        }
    }
    ports
}

/// What the callback of an input is given.
struct Context {
    port: usize,
    to: Sender<Message>,
}

/// What the callback passes on.
pub enum Message {
    Bytes(usize, Vec<u8>),
    /// A buffer for system exclusive messages that was filled and must be given back.
    Filled(usize, Vec<u8>, usize),
}

unsafe extern "system" fn arrived(_: usize, message: u32, instance: usize, a: usize, _: usize) {
    // SAFETY: the context of the input, which lives until it is closed.
    let context = unsafe { &*(instance as *const Context) };
    match message {
        MIM_DATA => {
            let bytes = (a as u32).to_le_bytes();
            let length = match bytes[0] {
                0xc0..=0xdf | 0xf1 | 0xf3 => 2,
                0x80..=0xbf | 0xe0..=0xef | 0xf2 => 3,
                _ => 1,
            };
            let _ = context
                .to
                .send(Message::Bytes(context.port, bytes[..length].to_vec()));
        }
        MIM_LONGDATA => {
            // SAFETY: a header added below, with what was recorded in it.
            let header = unsafe { &*(a as *const Header) };
            if header.recorded > 0 {
                // SAFETY: the buffer of the header.
                let bytes =
                    unsafe { std::slice::from_raw_parts(header.data, header.recorded as usize) };
                let _ = context
                    .to
                    .send(Message::Filled(context.port, bytes.to_vec(), a));
            }
        }
        _ => {}
    }
}

/// An open input.
pub struct Input {
    handle: usize,
    header: *mut Header,
    buffer: *mut [u8],
    context: *mut Context,
}

// SAFETY: the pointers are owned, and winmm is called from one thread at a time.
unsafe impl Send for Input {}

impl Input {
    /// Gives a filled buffer back to the device.
    pub fn again(&self, header: usize) {
        if header == self.header as usize {
            // SAFETY: the header of this open input.
            unsafe { midiInAddBuffer(self.handle, self.header, HEADER) };
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // The made-up one has nothing to close.
        if self.handle == 0 {
            return;
        }
        // SAFETY: the reset gives the buffer back and ends the callbacks before all is freed.
        unsafe {
            midiInReset(self.handle);
            midiInUnprepareHeader(self.handle, self.header, HEADER);
            midiInClose(self.handle);
            drop(Box::from_raw(self.header));
            drop(Box::from_raw(self.buffer));
            drop(Box::from_raw(self.context));
        }
    }
}

pub fn open_input(port: &Port, number: usize, to: Sender<Message>) -> Option<Input> {
    let id = port.input?;
    if fake().is_some() {
        return Some(Input {
            handle: 0,
            header: std::ptr::null_mut(),
            buffer: std::ptr::slice_from_raw_parts_mut(std::ptr::null_mut(), 0),
            context: std::ptr::null_mut(),
        });
    }
    let context = Box::into_raw(Box::new(Context { port: number, to }));
    let buffer = Box::into_raw(vec![0u8; 16 << 10].into_boxed_slice());
    let header = Box::into_raw(Box::new(Header {
        data: buffer.cast(),
        length: 16 << 10,
        recorded: 0,
        user: 0,
        flags: 0,
        next: std::ptr::null_mut(),
        reserved: 0,
        offset: 0,
        spare: [0; 8],
    }));
    let mut handle = 0;
    // SAFETY: the context outlives the input.
    let opened = unsafe {
        midiInOpen(
            &mut handle,
            id,
            arrived,
            context as usize,
            CALLBACK_FUNCTION,
        )
    } == 0;
    if !opened {
        // SAFETY: nothing else has them.
        unsafe {
            drop(Box::from_raw(header));
            drop(Box::from_raw(buffer));
            drop(Box::from_raw(context));
        }
        return None;
    }
    // SAFETY: a header and buffer that live as long as the input.
    unsafe {
        midiInPrepareHeader(handle, header, HEADER);
        midiInAddBuffer(handle, header, HEADER);
        midiInStart(handle);
    }
    Some(Input {
        handle,
        header,
        buffer,
        context,
    })
}

/// An open output.
pub enum Output {
    Device(usize),
    /// The file, and the port whose input gives the bytes back.
    Fake(std::path::PathBuf, usize, Sender<Message>),
}

impl Output {
    pub fn open(port: &Port, number: usize, to: Sender<Message>) -> Option<Output> {
        let id = port.output?;
        if let Some(file) = fake() {
            return Some(Output::Fake(file, number, to));
        }
        let mut handle = 0;
        // SAFETY: no callback.
        (unsafe { midiOutOpen(&mut handle, id, 0, 0, 0) } == 0).then_some(Output::Device(handle))
    }

    /// Sends whole messages, and system exclusive ones in pieces.
    pub fn send(&self, bytes: &[u8]) {
        match self {
            Output::Fake(file, port, back) => {
                let open = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(file);
                if let Ok(mut f) = open {
                    let _ = f.write_all(bytes);
                }
                let _ = back.send(Message::Bytes(*port, bytes.to_vec()));
            }
            &Output::Device(handle) => {
                if matches!(bytes.first(), Some(0x80..=0xef | 0xf1..=0xf6 | 0xf8..))
                    && bytes.len() <= 3
                {
                    let mut message = [0; 4];
                    message[..bytes.len()].copy_from_slice(bytes);
                    // SAFETY: an open output.
                    unsafe { midiOutShortMsg(handle, u32::from_le_bytes(message)) };
                    return;
                }
                let mut data = bytes.to_vec();
                let mut header = Header {
                    data: data.as_mut_ptr(),
                    length: data.len() as u32,
                    recorded: data.len() as u32,
                    user: 0,
                    flags: 0,
                    next: std::ptr::null_mut(),
                    reserved: 0,
                    offset: 0,
                    spare: [0; 8],
                };
                // SAFETY: the header and data live until the device is done with them.
                unsafe {
                    if midiOutPrepareHeader(handle, &mut header, HEADER) != 0 {
                        return;
                    }
                    midiOutLongMsg(handle, &mut header, HEADER);
                    // `MIDIERR_STILLPLAYING`.
                    let mut tries = 0;
                    while midiOutUnprepareHeader(handle, &mut header, HEADER) == 65 && tries < 2000
                    {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        tries += 1;
                    }
                }
            }
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let &mut Output::Device(handle) = self {
            // SAFETY: an open output; the reset silences notes left on.
            unsafe {
                midiOutReset(handle);
                midiOutClose(handle);
            }
        }
    }
}
