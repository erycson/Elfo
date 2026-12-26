//! Reading the Windows console. A signal has to end the read, and `CancelSynchronousIo` is no way
//! to do it: when it finds a read of the console it may never return, nor end the read. So a read
//! that Windows edits as a line is ended by a character it wakes up at ([`interrupt`]), and one of
//! single keys only begins with a key there to read.

use super::io_errno;
use crate::ram::common;
use crate::shape::{shapes, shared};
use crate::sys::errno::ERESTART;
use crate::{signals, threads};
use std::mem::zeroed;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, SetLastError,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_READCONSOLE_CONTROL, ENABLE_LINE_INPUT, GetConsoleMode, GetStdHandle, INPUT_RECORD,
    KEY_EVENT, KEY_EVENT_RECORD, PeekConsoleInputW, ReadConsoleW, STD_INPUT_HANDLE,
    WriteConsoleInputW,
};
use windows_sys::Win32::System::Threading::{
    INFINITE, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_MENU, VK_SHIFT, VkKeyScanW};

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ReadConsoleInputExW(
        input: HANDLE,
        buffer: *mut INPUT_RECORD,
        length: u32,
        read: *mut u32,
        flags: u16,
    ) -> i32;
}

const CONSOLE_READ_NOWAIT: u16 = 2;
/// The character a line read wakes up at. No key gives it with the key code 0.
const WAKE: u16 = 0x1f;
/// Characters of one read.
const LONGEST: usize = 4096;
/// What the console calls Ctrl+Z at the start of a line: the end of the input.
const END: u16 = 0x1a;

/// What was typed and no program has read: it is the terminal's, so of all of them. Zeroed is
/// empty.
#[repr(C)]
struct Typed {
    /// Of a line that was handed over, from `at` to `len`.
    at: usize,
    len: usize,
    bytes: [u8; LONGEST * 3],
    /// Of the line being typed when a signal ended the read.
    begun: usize,
    line: [u16; LONGEST],
}
shared!(Typed {
    at,
    len,
    bytes,
    begun,
    line
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Typed);

impl Typed {
    /// With the lock held.
    fn of_the_container() -> &'static mut Typed {
        let root = common::typed_root();
        // SAFETY: the lock gives exclusive access; a zeroed block is valid.
        unsafe {
            if root.read() == 0 {
                root.write(common::sure(|| common::allocate_of::<Typed>(0)));
            }
            &mut *(root.read() as *mut Typed)
        }
    }

    fn take(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.len - self.at);
        buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
        self.at += n;
        n
    }

    fn put(&mut self, text: &[u8]) {
        self.bytes[..text.len()].copy_from_slice(text);
        (self.at, self.len) = (0, text.len());
    }
}

fn mode(h: HANDLE) -> Option<u32> {
    let mut m = 0;
    // SAFETY: a plain query; an invalid handle makes it fail.
    (unsafe { GetConsoleMode(h, &mut m) } != 0).then_some(m)
}

/// `read` of the console at `h`; None if it is not one.
pub fn read(h: HANDLE, buf: &mut [u8]) -> Option<i64> {
    let mode = mode(h)?;
    if buf.is_empty() {
        return Some(0);
    }
    Some(match mode & ENABLE_LINE_INPUT {
        0 => read_keys(h, buf),
        _ => read_line(h, buf),
    })
}

/// Is there something to read? None if `h` is not a console.
pub fn ready(h: HANDLE) -> Option<bool> {
    mode(h)?;
    let _t = common::lock();
    let typed = Typed::of_the_container();
    Some(typed.at < typed.len || queued(h).iter().any(is_character))
}

/// The first events that wait to be read.
fn queued(h: HANDLE) -> Vec<INPUT_RECORD> {
    let mut events = vec![INPUT_RECORD::default(); 64];
    let mut n = 0;
    // SAFETY: buffer with 64 records.
    if unsafe { PeekConsoleInputW(h, events.as_mut_ptr(), 64, &mut n) } == 0 {
        n = 0;
    }
    events.truncate(n as usize);
    events
}

/// Takes `n` events out, without waiting for them.
fn discard(h: HANDLE, n: usize) {
    let mut events = vec![INPUT_RECORD::default(); n];
    let mut read = 0;
    // SAFETY: buffer with `n` records.
    unsafe {
        ReadConsoleInputExW(
            h,
            events.as_mut_ptr(),
            n as u32,
            &mut read,
            CONSOLE_READ_NOWAIT,
        )
    };
}

fn key(e: &INPUT_RECORD) -> Option<(KEY_EVENT_RECORD, u16)> {
    if u32::from(e.EventType) != KEY_EVENT {
        return None;
    }
    // SAFETY: KeyEvent is valid when EventType is KEY_EVENT.
    unsafe { Some((e.Event.KeyEvent, e.Event.KeyEvent.uChar.UnicodeChar)) }
}

fn is_wake(e: &INPUT_RECORD) -> bool {
    key(e).is_some_and(|(k, c)| c == WAKE && k.wVirtualKeyCode == 0)
}

/// Whether a read of keys gives a character for the event. The others it takes and goes on waiting.
fn is_character(e: &INPUT_RECORD) -> bool {
    let Some((k, c)) = key(e) else { return false };
    if k.bKeyDown == 0 {
        // The end of Alt and the number of a character.
        return c != 0 && k.wVirtualKeyCode == VK_MENU;
    }
    if c != 0 {
        return !is_wake(e);
    }
    // The null character is a key too, which depends on the keyboard.
    if matches!(k.wVirtualKeyCode, 0 | VK_SHIFT | VK_CONTROL | VK_MENU) {
        return false;
    }
    // SAFETY: no preconditions.
    let null = unsafe { VkKeyScanW(0) } as u16;
    let held = |bits: u32| k.dwControlKeyState & bits != 0;
    let state = u16::from(held(0x10)) | u16::from(held(0xc)) << 1 | u16::from(held(0x3)) << 2;
    null != u16::MAX && k.wVirtualKeyCode == null & 0xff && state == null >> 8
}

/// Keys as they come.
fn read_keys(h: HANDLE, buf: &mut [u8]) -> i64 {
    loop {
        {
            // Whoever else reads the console leaves what this one saw there.
            let _t = common::lock();
            let n = Typed::of_the_container().take(buf);
            if n > 0 {
                return n as i64;
            }
            let events = queued(h);
            let others = events.iter().take_while(|e| !is_character(e)).count();
            if others > 0 {
                discard(h, others);
            }
            if others < events.len() {
                let mut n = 0;
                // SAFETY: the caller's buffer.
                let ok = unsafe {
                    ReadFile(
                        h,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut n,
                        std::ptr::null_mut(),
                    )
                };
                return match ok {
                    0 => io_errno(&std::io::Error::last_os_error()),
                    _ => i64::from(n),
                };
            }
            if others > 0 {
                continue;
            }
        }
        if signals::delivery() || threads::dying() {
            return -ERESTART;
        }
        let both = [h, threads::event()];
        let n = if both[1].is_null() { 1 } else { 2 };
        // SAFETY: the console and this thread's event.
        threads::run_blocking(|| unsafe {
            WaitForMultipleObjects(n, both.as_ptr(), 0, INFINITE);
        });
    }
}

/// A line, which Windows edits and shows as it is typed.
fn read_line(h: HANDLE, buf: &mut [u8]) -> i64 {
    let mut text = vec![0u16; LONGEST];
    loop {
        let begun = {
            let _t = common::lock();
            let typed = Typed::of_the_container();
            let n = typed.take(buf);
            if n > 0 {
                return n as i64;
            }
            let n = std::mem::take(&mut typed.begun);
            text[..n].copy_from_slice(&typed.line[..n]);
            n
        };
        let control = CONSOLE_READCONSOLE_CONTROL {
            nLength: size_of::<CONSOLE_READCONSOLE_CONTROL>() as u32,
            nInitialChars: begun as u32,
            dwCtrlWakeupMask: 1 << WAKE,
            dwControlKeyState: 0,
        };
        let mut n = 0;
        let read = threads::read_blocking(|| {
            // SAFETY: a buffer of LONGEST characters and the control block.
            unsafe {
                SetLastError(0);
                let ok = ReadConsoleW(
                    h,
                    text.as_mut_ptr().cast(),
                    LONGEST as u32,
                    &mut n,
                    &control,
                );
                (ok != 0, GetLastError())
            }
        });
        let keep = |line: &[u16]| {
            if line.is_empty() {
                return;
            }
            let _t = common::lock();
            let typed = Typed::of_the_container();
            typed.line[..line.len()].copy_from_slice(line);
            typed.begun = line.len();
        };
        match read {
            None => {
                keep(&text[..begun]);
                return -ERESTART;
            }
            // Ctrl+C drops the line.
            Some((_, ERROR_OPERATION_ABORTED)) if n == 0 => continue,
            Some((false, e)) => return io_errno(&std::io::Error::from_raw_os_error(e as i32)),
            Some(_) => {}
        }
        let text = &text[..n as usize];
        if text.contains(&WAKE) {
            keep(
                &text
                    .iter()
                    .copied()
                    .filter(|c| *c != WAKE)
                    .collect::<Vec<_>>(),
            );
            continue;
        }
        if text.first().is_none_or(|c| *c == END) {
            return 0;
        }
        let _t = common::lock();
        Typed::of_the_container().put(String::from_utf16_lossy(text).as_bytes());
    }
}

/// Ends the line read of another thread of this process: until `over` says that it is. A read that
/// is yet to begin finds the character waiting for it.
pub fn interrupt(over: impl Fn() -> bool) {
    // SAFETY: no preconditions.
    let own = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // The one of the process may be for reading only.
    let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
    // SAFETY: the name ends in zero.
    let opened = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let h = if opened == INVALID_HANDLE_VALUE {
        own
    } else {
        opened
    };
    let mut turns = 0;
    while !over() {
        // Another process that reads the console may have taken it.
        if !queued(h).iter().any(is_wake) {
            // SAFETY: zeroed is a valid record.
            let mut e: INPUT_RECORD = unsafe { zeroed() };
            e.EventType = KEY_EVENT as u16;
            e.Event.KeyEvent.bKeyDown = 1;
            e.Event.KeyEvent.wRepeatCount = 1;
            e.Event.KeyEvent.uChar.UnicodeChar = WAKE;
            let mut n = 0;
            // SAFETY: one record.
            unsafe { WriteConsoleInputW(h, &e, 1, &mut n) };
        }
        threads::pause(&mut turns);
    }
    // The line may have ended by itself.
    if queued(h).first().is_some_and(is_wake) {
        discard(h, 1);
    }
    if opened != INVALID_HANDLE_VALUE {
        // SAFETY: opened above.
        unsafe { CloseHandle(opened) };
    }
}

/// Hands `typed` the keys of a console in raw VT mode as they come, in UTF-8, until it says to
/// stop (false) or the console is gone. For a thread of the loader, the only one to read it.
pub fn keys(h: HANDLE, mut typed: impl FnMut(&[u8]) -> bool) {
    let mut text = vec![0u16; LONGEST];
    // Half of a character outside the first 64 Ki, whose other half is yet to come.
    let mut half = 0;
    loop {
        // SAFETY: a handle of the process.
        unsafe { WaitForSingleObject(h, INFINITE) };
        if mode(h).is_none() {
            return;
        }
        let events = queued(h);
        let others = events.iter().take_while(|e| !is_character(e)).count();
        if others > 0 {
            discard(h, others);
        }
        if others == events.len() {
            continue;
        }
        let mut n = 0;
        // `ReadFile` would take a `^Z` for the end of the input.
        // SAFETY: a buffer of LONGEST characters.
        let ok = unsafe {
            ReadConsoleW(
                h,
                text[half..].as_mut_ptr().cast(),
                (LONGEST - half) as u32,
                &mut n,
                std::ptr::null(),
            )
        };
        if ok == 0 {
            return;
        }
        let n = half + n as usize;
        let whole = n - usize::from(n > 0 && matches!(text[n - 1], 0xd800..0xdc00));
        if whole > 0 && !typed(String::from_utf16_lossy(&text[..whole]).as_bytes()) {
            return;
        }
        text.copy_within(whole..n, 0);
        half = n - whole;
    }
}
