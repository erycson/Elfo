//! The window server, in the parent process (outside the AppContainer): one Win32 window per
//! Wayland window, painted from the section the compositor writes. All windows belong to one
//! thread; input is sent back as fixed-size records through a pipe.

mod clipboard;
mod drag_out;
mod drop;
mod lock;
mod shape;

use super::keymap::Keymap;
use super::*;
use std::collections::HashMap;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, CreateFontW, DEFAULT_CHARSET, ETO_OPAQUE, ExtTextOutW, FIXED_PITCH,
    GdiFlush, GetTextMetricsW, ScreenToClient, SetBkColor, SetTextColor, TEXTMETRICW,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BLACK_BRUSH, BeginPaint, BitBlt, ClientToScreen, CreateBitmap,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
    FillRect, GetStockObject, InvalidateRect, PAINTSTRUCT, SRCCOPY, SelectObject,
};
use windows_sys::Win32::System::DataExchange::{AddClipboardFormatListener, GetClipboardOwner};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_CAPITAL, VK_CONTROL, VK_LMENU, VK_LWIN, VK_RMENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Sent to the control window with a `&Command` in `lparam`.
const WM_COMMAND_GUI: u32 = WM_APP + 1;

enum Command<'a> {
    Buffer {
        id: u32,
        size: (u32, u32),
        flags: u32,
        parent: u32,
        at: (i32, i32),
        title: &'a str,
        section: HANDLE,
    },
    Title(u32, &'a str),
    Limits(u32, [u32; 4]),
    Shape(u32, u32, Option<Vec<[i32; 4]>>),
    Destroy(u32),
    Drag(bool),
    Lock(u32, u32),
    DragOut,
    Action(u32, u32),
    Place(u32, (i32, i32)),
    Cursor {
        id: u32,
        size: (u32, u32),
        hot: (u32, u32),
        pixels: &'a [u8],
    },
    Copy(&'a str, &'a [u8]),
}

struct Window {
    hwnd: usize,
    dc: usize,
    bitmap: usize,
    size: (u32, u32),
    flags: u32,
    /// Window style and place before going full screen.
    restore: Option<(u32, [i32; 4])>,
    /// The program's cursor: none is the arrow, 0 hides it.
    cursor: Option<usize>,
    /// Smallest and largest content the program takes (0: any).
    limits: [u32; 4],
    /// Rectangles of the shape and of where the pointer is taken (none: everywhere).
    shape: Option<Vec<[i32; 4]>>,
    input: Option<Vec<[i32; 4]>>,
    /// The window has a region now.
    region: bool,
}

#[derive(Default)]
struct State {
    windows: HashMap<u32, Window>,
    ids: HashMap<usize, u32>,
    /// Window under the mouse.
    inside: Option<u32>,
    buttons: u32,
    modifiers: (u32, u32),
    /// A drag between programs is under way.
    dragging: bool,
    /// Its pointer was said to be outside the windows.
    outside: bool,
    /// Window with the keyboard. The clipboard is only served while there is one.
    focus: Option<u32>,
    /// How the programs hold the mouse of their windows (`LOCK_*`).
    locks: HashMap<u32, u32>,
    /// The pointer is held now.
    clipped: bool,
    /// Where an absolute device last was.
    place: Option<(i32, i32)>,
}

struct Server {
    control: usize,
    events: Sender<[u8; EVENT_SIZE]>,
    keymap: String,
    altgr: bool,
    keysyms: Vec<u32>,
}

static SERVER: OnceLock<Server> = OnceLock::new();
/// The control window, for code of the UI thread.
static CONTROL: OnceLock<usize> = OnceLock::new();
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Where the event writer sends: the pipe of the compositor now running.
static PIPE: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn hidden() -> bool {
    std::env::var_os("ELFO_GUI_HIDDEN").is_some()
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn emit(kind: u32, window: u32, a: i32, b: i32, c: u32) {
    let Some(server) = SERVER.get() else {
        return;
    };
    let mut record = [0u8; EVENT_SIZE];
    for (k, v) in [kind, window, a as u32, b as u32, c, 0].iter().enumerate() {
        record[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let _ = server.events.send(record);
}

fn start_server() -> Option<&'static Server> {
    if let Some(s) = SERVER.get() {
        return Some(s);
    }
    let (ready, control) = channel();
    std::thread::spawn(move || ui_thread(ready));
    let (control, keymap): (usize, Keymap) = control.recv().ok()?;
    let (events, queue) = channel::<[u8; EVENT_SIZE]>();
    // A thread of its own: a compositor that is slow to read must not stop the windows.
    std::thread::spawn(move || {
        for record in queue {
            if let Some(pipe) = PIPE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                let _ = pipe.write_all(&record);
            }
        }
    });
    let _ = CONTROL.set(control);
    Some(SERVER.get_or_init(|| Server {
        control,
        events,
        keymap: keymap.text,
        altgr: keymap.altgr,
        keysyms: keymap.keysyms,
    }))
}

fn ui_thread(ready: Sender<(usize, Keymap)>) {
    // SAFETY: registration of two window classes and the message loop of this thread.
    unsafe {
        // One pixel of the program is one pixel of the screen.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(std::ptr::null());
        let mut class: WNDCLASSEXW = std::mem::zeroed();
        class.cbSize = size_of::<WNDCLASSEXW>() as u32;
        class.hInstance = instance;
        class.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        class.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        let name = wide("ElfoWindow");
        class.lpfnWndProc = Some(window_proc);
        class.lpszClassName = name.as_ptr();
        RegisterClassExW(&class);
        let control_name = wide("ElfoControl");
        class.lpfnWndProc = Some(control_proc);
        class.lpszClassName = control_name.as_ptr();
        RegisterClassExW(&class);
        let control = CreateWindowExW(
            0,
            control_name.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if !hidden() {
            AddClipboardFormatListener(control);
        }
        let keymap = super::keymap::build();
        if ready.send((control as usize, keymap)).is_err() {
            return;
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn send(server: &Server, command: &Command<'_>) {
    // SAFETY: SendMessage returns only after the UI thread is done with the borrowed command.
    unsafe {
        SendMessageW(
            server.control as HWND,
            WM_COMMAND_GUI,
            0,
            std::ptr::from_ref(command) as LPARAM,
        )
    };
}

/// One request of the compositor. `give` puts a handle of this process into the compositor's,
/// returning its value there.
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
    let text = |k: usize| String::from_utf8_lossy(data.get(k * 4..).unwrap_or_default());
    let server = start_server().ok_or_else(bad)?;
    let mut reply = Vec::new();
    match code {
        OPEN => {
            let (read, write) = crate::hostfs::pipe()?;
            // The compositor reads without blocking, as the loader reads every pipe.
            let mode = windows_sys::Win32::System::Pipes::PIPE_NOWAIT;
            // SAFETY: the read end made above.
            unsafe {
                windows_sys::Win32::System::Pipes::SetNamedPipeHandleState(
                    read.as_raw_handle() as HANDLE,
                    &mode,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            let theirs = give(read.as_raw_handle() as HANDLE)?;
            *PIPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(write);
            reply.extend_from_slice(&(theirs as usize as u64).to_le_bytes());
            // SAFETY: no preconditions.
            let screen = unsafe { [GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)] };
            for v in screen {
                reply.extend_from_slice(&(v.max(1) as u32).to_le_bytes());
            }
            reply.extend_from_slice(&(server.keymap.len() as u32).to_le_bytes());
            reply.extend_from_slice(server.keymap.as_bytes());
            for k in &server.keysyms {
                reply.extend_from_slice(&k.to_le_bytes());
            }
        }
        BUFFER => {
            let (id, w, h) = (word(0)?, word(1)?, word(2)?);
            if w == 0 || h == 0 || w > 16384 || h > 16384 {
                return Err(bad());
            }
            // SAFETY: a paging-file section of the size of the window.
            let section = unsafe {
                CreateFileMappingW(
                    -1isize as HANDLE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    w * h * 4,
                    std::ptr::null(),
                )
            };
            if section.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let theirs = give(section);
            if let Ok(theirs) = &theirs {
                send(
                    server,
                    &Command::Buffer {
                        id,
                        size: (w, h),
                        flags: word(3)?,
                        parent: word(4)?,
                        at: (word(5)? as i32, word(6)? as i32),
                        title: &text(7),
                        section,
                    },
                );
                reply.extend_from_slice(&(*theirs as usize as u64).to_le_bytes());
            }
            // SAFETY: the bitmap and the compositor keep the section alive.
            unsafe { CloseHandle(section) };
            theirs?;
        }
        PRESENT => {
            let id = word(0)?;
            let (x, y) = (word(1)? as i32, word(2)? as i32);
            let area = RECT {
                left: x,
                top: y,
                right: x.saturating_add(word(3)? as i32),
                bottom: y.saturating_add(word(4)? as i32),
            };
            if let Some(hwnd) = state(|s| s.windows.get(&id).map(|w| w.hwnd)) {
                // SAFETY: a window handle; invalid ones are refused by the system.
                unsafe { InvalidateRect(hwnd as HWND, &area, 0) };
            }
        }
        TITLE => send(server, &Command::Title(word(0)?, &text(1))),
        LIMITS => send(
            server,
            &Command::Limits(word(0)?, [word(1)?, word(2)?, word(3)?, word(4)?]),
        ),
        SHAPE => {
            let rects = data.get(12..).ok_or_else(bad)?;
            if rects.len() % 16 != 0 || rects.len() / 16 > MAX_SHAPE {
                return Err(bad());
            }
            let rects = rects.as_chunks::<16>().0.iter().map(|r| {
                std::array::from_fn(|k| {
                    let v = i32::from_le_bytes(std::array::from_fn(|b| r[k * 4 + b]));
                    v.clamp(-(1 << 16), 1 << 16)
                })
            });
            let rects = (word(2)? != 0).then(|| rects.collect());
            send(server, &Command::Shape(word(0)?, word(1)?, rects));
        }
        WARP => {
            let (x, y) = (word(0)? as i32, word(1)? as i32);
            // Hidden windows leave the user's pointer alone.
            if !hidden() && state(|s| s.focus).is_some() {
                // SAFETY: plain call.
                unsafe { SetCursorPos(x, y) };
            }
        }
        DRAG => send(server, &Command::Drag(word(0)? != 0)),
        DRAG_FILE => {
            let length = word(2)? as usize;
            let (name, data) = data
                .get(12..)
                .and_then(|d| d.split_at_checked(length))
                .ok_or_else(bad)?;
            let name = String::from_utf8_lossy(name);
            drag_out::stage(word(0)?, word(1)? != 0, &name, data).map_err(|_| bad())?;
        }
        DRAG_OUT => send(server, &Command::DragOut),
        POINTER_LOCK => send(server, &Command::Lock(word(0)?, word(1)?)),
        DROP_GET => reply = drop::get(word(0)?, word(1)? as usize, word(2)?),
        DESTROY => send(server, &Command::Destroy(word(0)?)),
        ACTION => send(server, &Command::Action(word(0)?, word(1)?)),
        CURSOR => {
            let (w, h) = (word(1)?, word(2)?);
            let pixels = data.get(20..).ok_or_else(bad)?;
            if w > MAX_CURSOR || h > MAX_CURSOR || pixels.len() != w as usize * h as usize * 4 {
                return Err(bad());
            }
            send(
                server,
                &Command::Cursor {
                    id: word(0)?,
                    size: (w, h),
                    hot: (word(3)?, word(4)?),
                    pixels,
                },
            );
        }
        PLACE => send(
            server,
            &Command::Place(word(0)?, (word(1)? as i32, word(2)? as i32)),
        ),
        FONT => reply = font(word(0)?, word(1)?, word(2)?).ok_or_else(bad)?,
        CLIPBOARD_SET => {
            if data.len() > MAX_CLIPBOARD || state(|s| s.focus).is_none() {
                return Err(bad());
            }
            // The length of the text, the text, then the image.
            let length = word(0)? as usize;
            let (text, png) = data
                .get(4..)
                .and_then(|d| d.split_at_checked(length))
                .ok_or_else(bad)?;
            let text = String::from_utf8_lossy(text);
            if hidden() {
                clipboard::set(std::ptr::null_mut(), &text, png);
            } else {
                send(server, &Command::Copy(&text, png));
            }
        }
        CLIPBOARD_GET => {
            if state(|s| s.focus).is_none() {
                return Err(bad());
            }
            reply = match word(0)? {
                0 => clipboard::text().into_bytes(),
                _ => clipboard::png(),
            };
        }
        _ => return Err(bad()),
    }
    Ok(reply)
}

/// Window style of a set of `BUFFER` flags.
fn style(flags: u32) -> (u32, u32) {
    if flags & POPUP != 0 {
        (WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)
    } else if flags & BORDERLESS != 0 {
        (WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU, WS_EX_APPWINDOW)
    } else {
        (WS_OVERLAPPEDWINDOW, WS_EX_APPWINDOW)
    }
}

/// Outer size of a window whose client area is `size`.
fn outer(hwnd: HWND, flags: u32, size: (u32, u32)) -> (i32, i32) {
    let (style, extended) = style(flags);
    let mut r = RECT {
        left: 0,
        top: 0,
        right: size.0 as i32,
        bottom: size.1 as i32,
    };
    // SAFETY: valid rectangle; the window may be null (then the system DPI is used).
    unsafe {
        let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
        windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi(
            &mut r,
            style,
            0,
            extended,
            if dpi == 0 { 96 } else { dpi },
        );
    }
    (r.right - r.left, r.bottom - r.top)
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    // SAFETY: valid out pointer.
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut r);
        ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
    }
}

/// Runs a command on the UI thread.
fn run(command: &Command<'_>) {
    match *command {
        Command::Buffer {
            id,
            size,
            flags,
            parent,
            at,
            title,
            section,
        } => buffer(id, size, flags, parent, at, title, section),
        Command::Title(id, title) => {
            if let Some(hwnd) = state(|s| s.windows.get(&id).map(|w| w.hwnd)) {
                // SAFETY: a window of this thread.
                unsafe { SetWindowTextW(hwnd as HWND, wide(title).as_ptr()) };
            }
        }
        Command::Limits(id, limits) => state(|s| {
            if let Some(w) = s.windows.get_mut(&id) {
                // Past this, a window is no window.
                w.limits = limits.map(|v| v.min(1 << 15));
            }
        }),
        Command::Shape(id, kind, ref rects) => shape::set(id, kind, rects.clone()),
        Command::Destroy(id) => {
            let window = state(|s| {
                let w = s.windows.remove(&id)?;
                s.locks.remove(&id);
                s.ids.remove(&w.hwnd);
                if s.inside == Some(id) {
                    s.inside = None;
                }
                if s.focus == Some(id) {
                    s.focus = None;
                }
                Some(w)
            });
            if let Some(w) = window {
                // SAFETY: objects of this window, used by nothing else.
                unsafe {
                    drop::revoke(w.hwnd as HWND);
                    DestroyWindow(w.hwnd as HWND);
                    DeleteDC(w.dc as _);
                    DeleteObject(w.bitmap as _);
                    if let Some(c) = w.cursor.filter(|&c| c != 0) {
                        DestroyIcon(c as HICON);
                    }
                }
            }
        }
        Command::Action(id, action) => act(id, action),
        Command::Drag(on) => set_dragging(on),
        Command::Lock(id, mode) => lock::set(id, mode),
        Command::DragOut => drag_outside(),
        Command::Place(id, at) => place(id, at),
        Command::Cursor {
            id,
            size,
            hot,
            pixels,
        } => set_cursor(id, size, hot, pixels),
        Command::Copy(text, png) => {
            if let Some(&control) = CONTROL.get() {
                clipboard::set(control as HWND, text, png);
            }
        }
    }
}

/// A cursor from premultiplied BGRA pixels.
fn make_cursor(size: (u32, u32), hot: (u32, u32), pixels: &[u8]) -> Option<usize> {
    // SAFETY: the bitmaps have the sizes given, and are only used to make the icon.
    unsafe {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = size.0 as i32;
        info.bmiHeader.biHeight = -(size.1 as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(
            std::ptr::null_mut(),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if color.is_null() {
            return None;
        }
        let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), pixels.len());
        // Windows wants the colours not multiplied by the alpha.
        for (to, from) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixels.as_chunks::<4>().0)
        {
            let alpha = u32::from(from[3]);
            for k in 0..3 {
                to[k] = (u32::from(from[k]) * 255)
                    .checked_div(alpha)
                    .map_or(0, |v| v.min(255) as u8);
            }
            to[3] = from[3];
        }
        // The mask is not looked at when the colours have alpha.
        let zeros = vec![0u8; (size.0 as usize).div_ceil(16) * 2 * size.1 as usize];
        let mask = CreateBitmap(size.0 as i32, size.1 as i32, 1, 1, zeros.as_ptr().cast());
        let icon = ICONINFO {
            fIcon: 0,
            xHotspot: hot.0.min(size.0.saturating_sub(1)),
            yHotspot: hot.1.min(size.1.saturating_sub(1)),
            hbmMask: mask,
            hbmColor: color,
        };
        let cursor = CreateIconIndirect(&icon);
        DeleteObject(mask as _);
        DeleteObject(color as _);
        (!cursor.is_null()).then_some(cursor as usize)
    }
}

/// Moves a window so that its content is at `at` on the screen.
fn place(id: u32, at: (i32, i32)) {
    let Some(hwnd) = state(|s| s.windows.get(&id).map(|w| w.hwnd as HWND)) else {
        return;
    };
    // SAFETY: a window of this thread.
    unsafe {
        let mut outer: RECT = std::mem::zeroed();
        let mut content = POINT { x: 0, y: 0 };
        GetWindowRect(hwnd, &mut outer);
        ClientToScreen(hwnd, &mut content);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            at.0.saturating_sub(content.x - outer.left),
            at.1.saturating_sub(content.y - outer.top),
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Tells the compositor where the content of a window is.
fn moved(id: u32, hwnd: HWND) {
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: a window of this thread.
    if unsafe { IsIconic(hwnd) == 0 && ClientToScreen(hwnd, &mut at) != 0 } {
        emit(E_MOVE, id, at.x, at.y, 0);
    }
}

/// One of the cursors of Windows, for the cursor of X's cursor font a program asked for.
fn system_cursor(glyph: u32) -> Option<usize> {
    let name = match glyph {
        152 => IDC_IBEAM,
        58 | 60 => IDC_HAND,
        26 | 150 => IDC_WAIT,
        96 | 108 => IDC_SIZEWE,
        112 | 116 => IDC_SIZENS,
        12 | 14 => IDC_SIZENWSE,
        134 | 136 => IDC_SIZENWSE,
        52 => IDC_SIZEALL,
        30 | 34 | 130 => IDC_CROSS,
        0 => IDC_NO,
        _ => IDC_ARROW,
    };
    // SAFETY: a cursor of the system, copied so that it is destroyed as the others are.
    let cursor = unsafe { CopyIcon(LoadCursorW(std::ptr::null_mut(), name)) };
    (!cursor.is_null()).then_some(cursor as usize)
}

/// The characters of the fonts given to X programs.
const FONT_RANGES: &[(u32, u32)] = &[
    (0x20, 0x7e),
    (0xa0, 0x17f),
    (0x2010, 0x2027),
    (0x20ac, 0x20ac),
    (0x2190, 0x2193),
    (0x2500, 0x259f),
];

/// A fixed-width font drawn by Windows: ascent, descent, width, count, then for each
/// character its code and coverage.
fn font(height: u32, width: u32, style: u32) -> Option<Vec<u8>> {
    if !(4..=128).contains(&height) || width > 128 {
        return None;
    }
    let face = wide("Consolas");
    // SAFETY: objects made and freed here; the bitmap has the size read below.
    unsafe {
        let font = CreateFontW(
            height as i32,
            width as i32,
            0,
            0,
            if style & 1 != 0 { 700 } else { 400 },
            u32::from(style & 2 != 0),
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            0,
            0,
            u32::from(ANTIALIASED_QUALITY),
            u32::from(FIXED_PITCH),
            face.as_ptr(),
        );
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if font.is_null() || dc.is_null() {
            return None;
        }
        let old_font = SelectObject(dc, font);
        let mut metrics: TEXTMETRICW = std::mem::zeroed();
        GetTextMetricsW(dc, &mut metrics);
        let ascent = metrics.tmAscent.clamp(1, 256) as usize;
        let descent = metrics.tmDescent.clamp(0, 256) as usize;
        let width = metrics.tmAveCharWidth.clamp(1, 256) as usize;
        let rows = ascent + descent;
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = width as i32;
        info.bmiHeader.biHeight = -(rows as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            std::ptr::null_mut(),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        let mut out = Vec::new();
        if !bitmap.is_null() {
            let old_bitmap = SelectObject(dc, bitmap);
            SetTextColor(dc, 0x00ff_ffff);
            SetBkColor(dc, 0);
            let count: u32 = FONT_RANGES.iter().map(|r| r.1 - r.0 + 1).sum();
            for v in [ascent as u32, descent as u32, width as u32, count] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let cell = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: rows as i32,
            };
            for code in FONT_RANGES.iter().flat_map(|r| r.0..=r.1) {
                let unit = code as u16;
                ExtTextOutW(dc, 0, 0, ETO_OPAQUE, &cell, &unit, 1, std::ptr::null());
                GdiFlush();
                let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), width * rows);
                out.extend_from_slice(&code.to_le_bytes());
                out.extend(pixels.iter().map(|&p| (p >> 8) as u8));
            }
            SelectObject(dc, old_bitmap);
            DeleteObject(bitmap);
        }
        SelectObject(dc, old_font);
        DeleteObject(font);
        DeleteDC(dc);
        (!out.is_empty()).then_some(out)
    }
}

fn set_cursor(id: u32, size: (u32, u32), hot: (u32, u32), pixels: &[u8]) {
    let cursor = if size == (0, 1) {
        let Some(cursor) = system_cursor(hot.0) else {
            return;
        };
        cursor
    } else if size.0 == 0 || size.1 == 0 {
        0
    } else {
        let Some(cursor) = make_cursor(size, hot, pixels) else {
            return;
        };
        cursor
    };
    let (old, inside) = state(|s| {
        let inside = s.inside == Some(id);
        match s.windows.get_mut(&id) {
            Some(w) => (w.cursor.replace(cursor), inside),
            None => (Some(cursor), false),
        }
    });
    // SAFETY: a cursor made here, or 0 (hidden); the old one is not shown any more.
    unsafe {
        if inside {
            SetCursor(cursor as HICON);
        }
        if let Some(old) = old.filter(|&c| c != 0) {
            DestroyIcon(old as HICON);
        }
    }
}

fn buffer(
    id: u32,
    size: (u32, u32),
    flags: u32,
    parent: u32,
    at: (i32, i32),
    title: &str,
    section: HANDLE,
) {
    // SAFETY: a top-down 32-bit DIB over the section, which has w * h * 4 bytes.
    let (dc, bitmap) = unsafe {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = size.0 as i32;
        info.bmiHeader.biHeight = -(size.1 as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            std::ptr::null_mut(),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            section,
            0,
        );
        if bitmap.is_null() {
            return;
        }
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        SelectObject(dc, bitmap);
        (dc as usize, bitmap as usize)
    };
    let existing = state(|s| {
        let w = s.windows.get_mut(&id)?;
        let old = (w.dc, w.bitmap);
        (w.dc, w.bitmap, w.size) = (dc, bitmap, size);
        Some((w.hwnd, old, w.flags))
    });
    if let Some((hwnd, old, flags)) = existing {
        let hwnd = hwnd as HWND;
        // SAFETY: the previous objects of this window.
        unsafe {
            DeleteDC(old.0 as _);
            DeleteObject(old.1 as _);
            // The program chose another size: the window follows, unless the user is holding it.
            if client_size(hwnd) != size && IsZoomed(hwnd) == 0 && GetCapture() != hwnd {
                let (w, h) = outer(hwnd, flags, size);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    w,
                    h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        return;
    }
    let owner = state(|s| s.windows.get(&parent).map(|w| w.hwnd)).unwrap_or(0) as HWND;
    let popup = flags & POPUP != 0;
    let (window_style, extended) = style(flags);
    let (w, h) = outer(std::ptr::null_mut(), flags, size);
    let (mut x, mut y) = (CW_USEDEFAULT, CW_USEDEFAULT);
    // SAFETY: window creation on the UI thread.
    let hwnd = unsafe {
        if popup && !owner.is_null() {
            let mut point = POINT { x: at.0, y: at.1 };
            ClientToScreen(owner, &mut point);
            (x, y) = (point.x, point.y);
        } else if flags & SCREEN != 0 {
            (x, y) = at;
        } else if flags & BORDERLESS != 0 {
            (x, y) = (
                (GetSystemMetrics(SM_CXSCREEN) - w).max(0) / 2,
                (GetSystemMetrics(SM_CYSCREEN) - h).max(0) / 2,
            );
        }
        let class = wide("ElfoWindow");
        let title = wide(title);
        CreateWindowExW(
            extended,
            class.as_ptr(),
            title.as_ptr(),
            window_style,
            x,
            y,
            w,
            h,
            if popup { owner } else { std::ptr::null_mut() },
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    };
    // The frame of the monitor the window landed on may differ from the one assumed. Done
    // before the window is known, so that the program is not told of a resize.
    if client_size(hwnd) != size {
        let (w, h) = outer(hwnd, flags, size);
        // SAFETY: the window just made.
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                w,
                h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
    state(|s| {
        s.ids.insert(hwnd as usize, id);
        s.windows.insert(
            id,
            Window {
                hwnd: hwnd as usize,
                dc,
                bitmap,
                size,
                flags,
                restore: None,
                cursor: None,
                limits: [0; 4],
                shape: None,
                input: None,
                region: false,
            },
        );
    });
    moved(id, hwnd);
    if !popup {
        drop::register(hwnd, id);
    }
    // Tests run with their windows hidden.
    if !hidden() {
        // SAFETY: the window just made.
        unsafe {
            ShowWindow(hwnd, if popup { SW_SHOWNOACTIVATE } else { SW_SHOW });
            if !popup {
                SetForegroundWindow(hwnd);
            }
        }
    } else if !popup {
        state(|s| s.focus = Some(id));
        emit(E_FOCUS, id, 1, 0, clipboard::kinds());
        emit(E_ENTER, id, size.0 as i32 / 2, size.1 as i32 / 2, 0);
        drop::pretend(id, (size.0 as i32 / 2, size.1 as i32 / 2));
    }
}

fn act(id: u32, action: u32) {
    let Some((hwnd, flags, restore)) =
        state(|s| s.windows.get(&id).map(|w| (w.hwnd, w.flags, w.restore)))
    else {
        return;
    };
    let hwnd = hwnd as HWND;
    // SAFETY: a window of this thread.
    unsafe {
        match action {
            MINIMIZE => {
                ShowWindow(hwnd, SW_MINIMIZE);
            }
            MAXIMIZE => {
                ShowWindow(hwnd, SW_MAXIMIZE);
            }
            FULLSCREEN if restore.is_none() => {
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(hwnd, &mut r);
                let previous = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                state(|s| {
                    if let Some(w) = s.windows.get_mut(&id) {
                        w.restore = Some((
                            previous,
                            [r.left, r.top, r.right - r.left, r.bottom - r.top],
                        ));
                    }
                });
                SetWindowLongW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE) as i32);
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    0,
                    0,
                    GetSystemMetrics(SM_CXSCREEN),
                    GetSystemMetrics(SM_CYSCREEN),
                    SWP_FRAMECHANGED,
                );
            }
            RESTORE => {
                if let Some((previous, [x, y, w, h])) = restore {
                    state(|s| {
                        if let Some(w) = s.windows.get_mut(&id) {
                            w.restore = None;
                        }
                    });
                    SetWindowLongW(hwnd, GWL_STYLE, previous as i32);
                    SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_FRAMECHANGED);
                } else if IsZoomed(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
            }
            MOVE => drag(hwnd, HTCAPTION),
            a if a >= RESIZE && flags & POPUP == 0 => {
                // xdg_toplevel edges: top 1, bottom 2, left 4, right 8.
                let code = match a - RESIZE {
                    1 => HTTOP,
                    2 => HTBOTTOM,
                    4 => HTLEFT,
                    5 => HTTOPLEFT,
                    6 => HTBOTTOMLEFT,
                    8 => HTRIGHT,
                    9 => HTTOPRIGHT,
                    10 => HTBOTTOMRIGHT,
                    _ => return,
                };
                drag(hwnd, code);
            }
            _ => {}
        }
    }
}

/// Lets Windows move or resize the window, as if its frame had been grabbed.
fn drag(hwnd: HWND, part: u32) {
    let held = state(|s| std::mem::take(&mut s.buttons));
    // SAFETY: a window of this thread.
    unsafe {
        ReleaseCapture();
        PostMessageW(hwnd, WM_NCLBUTTONDOWN, part as WPARAM, 0);
    }
    // The modal loop eats the release: the program gets it now.
    if held & 1 != 0
        && let Some(id) = state(|s| s.ids.get(&(hwnd as usize)).copied())
    {
        emit(E_BUTTON, id, 0x110, 0, 0);
    }
}

unsafe extern "system" fn control_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_COMMAND_GUI {
        // SAFETY: `send` passes a command it keeps alive until this returns.
        run(unsafe { &*(l as *const Command<'_>) });
        return 0;
    }
    if msg == WM_CLIPBOARDUPDATE {
        // Not for what was copied from a window of the container.
        // SAFETY: no preconditions.
        if unsafe { GetClipboardOwner() } != hwnd
            && let Some(id) = state(|s| s.focus)
        {
            emit(E_CLIPBOARD, id, clipboard::kinds() as i32, 0, 0);
        }
        return 0;
    }
    // SAFETY: the default handling.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

/// XKB modifier masks: (held, locked).
fn modifiers() -> (u32, u32) {
    let altgr = SERVER.get().is_some_and(|s| s.altgr) && key_down(VK_RMENU);
    let mut held = 0;
    if key_down(VK_SHIFT) {
        held |= 1;
    }
    if altgr {
        held |= 128;
    } else {
        if key_down(VK_CONTROL) {
            held |= 4;
        }
        if key_down(VK_LMENU) || key_down(VK_RMENU) {
            held |= 8;
        }
    }
    if key_down(VK_LWIN) || key_down(VK_RWIN) {
        held |= 64;
    }
    // SAFETY: no preconditions.
    let caps = unsafe { GetKeyState(i32::from(VK_CAPITAL)) } & 1 != 0;
    (held, if caps { 2 } else { 0 })
}

fn send_modifiers(id: u32, always: bool) {
    let now = modifiers();
    if state(|s| std::mem::replace(&mut s.modifiers, now)) != now || always {
        emit(E_MODIFIERS, id, now.0 as i32, now.1 as i32, 0);
    }
}

/// evdev code of a key from its scancode.
fn evdev(scan: u32, extended: bool) -> Option<u32> {
    if !extended {
        return match scan {
            0x73 => Some(89),
            0x7e => Some(121),
            1..=0x58 => Some(scan),
            _ => None,
        };
    }
    Some(match scan {
        0x1c => 96,
        0x1d => 97,
        0x35 => 98,
        0x37 => 99,
        0x38 => 100,
        0x45 => 69,
        0x47 => 102,
        0x48 => 103,
        0x49 => 104,
        0x4b => 105,
        0x4d => 106,
        0x4f => 107,
        0x50 => 108,
        0x51 => 109,
        0x52 => 110,
        0x53 => 111,
        0x5b => 125,
        0x5c => 126,
        0x5d => 127,
        _ => return None,
    })
}

/// The position in an `lparam` of a mouse message.
fn position(l: LPARAM) -> (i32, i32) {
    (
        i32::from(l as u16 as i16),
        i32::from((l >> 16) as u16 as i16),
    )
}

/// Closes the menus when something else is clicked.
fn dismiss_popups(clicked: u32) {
    let popups: Vec<u32> = state(|s| {
        if s.windows
            .get(&clicked)
            .is_some_and(|w| w.flags & POPUP != 0)
        {
            return Vec::new();
        }
        s.windows
            .iter()
            .filter(|(_, w)| w.flags & POPUP != 0)
            .map(|(&id, _)| id)
            .collect()
    });
    for id in popups {
        emit(E_POPUP_DONE, id, clicked as i32, 0, 0);
    }
}

fn configure(id: u32, hwnd: HWND) {
    let size = client_size(hwnd);
    // SAFETY: a window of this thread.
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let known = state(|s| {
        s.windows
            .get(&id)
            .map(|w| (w.size, w.restore.is_some(), w.flags))
    });
    let Some((current, full, flags)) = known else {
        return;
    };
    if size.0 == 0 || size.1 == 0 || size == current || flags & POPUP != 0 {
        return;
    }
    let states = if maximized { MAXIMIZED } else { 0 } | if full { FULL } else { 0 };
    emit(E_CONFIGURE, id, size.0 as i32, size.1 as i32, states);
}

/// The window of the container under the pointer of a drag, though `from` holds the mouse.
fn drag_motion(from: HWND, l: LPARAM) {
    let (x, y) = position(l);
    let mut at = POINT { x, y };
    // SAFETY: plain calls on a window of this thread.
    let under = unsafe {
        ClientToScreen(from, &mut at);
        WindowFromPoint(at)
    };
    let id = state(|s| s.ids.get(&(under as usize)).copied());
    let screen = (at.x as u16 as u32) | (at.y as u16 as u32) << 16;
    if let Some(id) = id {
        // SAFETY: a window of this thread.
        unsafe { ScreenToClient(under, &mut at) };
        if let Some(old) = state(|s| s.inside.replace(id)).filter(|&old| old != id) {
            emit(E_LEAVE, old, 0, 0, 0);
        }
        // With the place on the screen, where a program may move what it shows of the drag.
        emit(E_MOTION, id, at.x, at.y, screen);
    } else {
        if let Some(old) = state(|s| s.inside.take()) {
            emit(E_LEAVE, old, 0, 0, 0);
        }
        if !state(|s| std::mem::replace(&mut s.outside, true))
            && let Some(id) = state(|s| s.ids.get(&(from as usize)).copied())
        {
            emit(E_OUTSIDE, id, 0, 0, 0);
        }
    }
}

/// What was staged goes on as a drag of Windows, from the window that holds the mouse.
fn drag_outside() {
    // SAFETY: plain call for this thread.
    let holder = unsafe { GetCapture() };
    let Some(id) = state(|s| s.ids.get(&(holder as usize)).copied()) else {
        return;
    };
    state(|s| s.dragging = false);
    // Later: the drag is a loop of its own, and the compositor waits for this command.
    // SAFETY: plain call on a window of this thread.
    unsafe { PostMessageW(holder, WM_DRAG_OUT, id as WPARAM, 0) };
}

fn run_drag(holder: HWND, id: u32) {
    drag_out::run(holder);
    // The loop of the drag took the release of the button.
    if !hidden() {
        state(|s| s.buttons = 0);
        // SAFETY: plain call.
        unsafe { ReleaseCapture() };
        emit(E_BUTTON, id, 0x110, 0, 0);
    }
}

fn set_dragging(on: bool) {
    // The next move of the mouse enters its window anew.
    let last = state(|s| {
        s.dragging = on;
        match on {
            true => {
                s.outside = false;
                drag_out::clear();
                // `ELFO_GUI_DRAG_OVER=wayland`: of the Wayland windows only.
                let wayland =
                    std::env::var_os("ELFO_GUI_DRAG_OVER").is_some_and(|v| v == "wayland");
                s.windows
                    .keys()
                    .filter(|&&id| !wayland || id < crate::gui::X_HOST_IDS)
                    .max()
                    .copied()
            }
            false => {
                s.inside = None;
                None
            }
        }
    });
    // Tests have no mouse: the drag is over the newest window, and ends there.
    if let Some(id) = last
        && hidden()
    {
        emit(E_MOTION, id, 10, 10, 0);
        // Time for the program to say what it takes, as a person's hand would give.
        // `ELFO_GUI_DRAG_OUT`: the pointer leaves the windows before the release.
        let out = std::env::var_os("ELFO_GUI_DRAG_OUT").is_some();
        std::thread::spawn(move || {
            let pause = std::time::Duration::from_millis(500);
            std::thread::sleep(pause);
            if out {
                emit(E_LEAVE, id, 0, 0, 0);
                emit(E_OUTSIDE, id, 0, 0, 0);
                std::thread::sleep(pause);
            }
            emit(E_BUTTON, id, 0x110, 0, 0);
        });
    }
}

/// The window that holds the mouse of a drag runs that of Windows.
const WM_DRAG_OUT: u32 = WM_APP + 40;

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(id) = state(|s| s.ids.get(&(hwnd as usize)).copied()) else {
        // SAFETY: the default handling.
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    };
    if msg == WM_DISPLAYCHANGE {
        let size = (l as u32 & 0xffff, l as u32 >> 16);
        emit(E_SCREEN, id, size.0 as i32, size.1 as i32, 0);
    }
    let button = match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP => Some((0x110, 1)),
        WM_RBUTTONDOWN | WM_RBUTTONUP => Some((0x111, 2)),
        WM_MBUTTONDOWN | WM_MBUTTONUP => Some((0x112, 4)),
        _ => None,
    };
    if let Some((code, bit)) = button {
        let pressed = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
        if pressed {
            dismiss_popups(id);
        }
        if !pressed {
            // Before the capture ends, which would count as another release.
            state(|s| s.dragging = false);
        }
        let held = state(|s| {
            s.buttons = if pressed {
                s.buttons | bit
            } else {
                s.buttons & !bit
            };
            s.buttons
        });
        // SAFETY: keeps the release of a drag that leaves the window.
        unsafe {
            if pressed {
                SetCapture(hwnd);
            } else if held == 0 {
                ReleaseCapture();
            }
        }
        send_modifiers(id, false);
        emit(E_BUTTON, id, code, i32::from(pressed), 0);
        return 0;
    }
    match msg {
        WM_INPUT => {
            lock::moved(id, l);
            // SAFETY: the default handling, which frees the input.
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_DRAG_OUT => {
            run_drag(hwnd, w as u32);
            0
        }
        WM_MOUSEMOVE if state(|s| s.dragging) => {
            drag_motion(hwnd, l);
            0
        }
        // The capture was taken away: the release will not come.
        WM_CAPTURECHANGED if state(|s| std::mem::take(&mut s.dragging)) => {
            emit(E_BUTTON, id, 0x110, 0, 0);
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = position(l);
            if state(|s| s.inside.replace(id)) != Some(id) {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: valid structure.
                unsafe { TrackMouseEvent(&mut track) };
                emit(E_ENTER, id, x, y, 0);
            }
            emit(E_MOTION, id, x, y, 0);
            0
        }
        // WM_MOUSELEAVE
        0x02a3 if state(|s| s.dragging) => 0,
        0x02a3 => {
            state(|s| {
                if s.inside == Some(id) {
                    s.inside = None;
                }
            });
            emit(E_LEAVE, id, 0, 0, 0);
            0
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let notches = i32::from((w >> 16) as u16 as i16);
            // Wayland scrolls down with positive values: the opposite of Windows, vertically.
            let (axis, sign) = if msg == WM_MOUSEWHEEL {
                (0, -1)
            } else {
                (1, 1)
            };
            emit(E_AXIS, id, axis, sign * notches * 10 * 256 / 120, 0);
            0
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let scan = (l >> 16) as u32 & 0xff;
            let extended = l & (1 << 24) != 0;
            // Repeats are told apart: Wayland programs make their own.
            let repeat = pressed && l & (1 << 30) != 0;
            if let Some(code) = evdev(scan, extended) {
                send_modifiers(id, false);
                let state = if repeat { 2 } else { i32::from(pressed) };
                emit(E_KEY, id, code as i32, state, 0);
                send_modifiers(id, false);
            }
            // Alt+F4 stays Windows'; other Alt keys do not open the window menu.
            // SAFETY: the default handling.
            // On a desktop Alt+F4 is the window manager's.
            let desktop = state(|s| s.windows.get(&id).is_some_and(|w| w.flags & DESKTOP != 0));
            if matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP) && scan == 0x3e && !desktop {
                return unsafe { DefWindowProcW(hwnd, msg, w, l) };
            }
            0
        }
        WM_SETFOCUS => {
            state(|s| s.focus = Some(id));
            emit(E_FOCUS, id, 1, 0, clipboard::kinds());
            send_modifiers(id, true);
            lock::apply();
            0
        }
        WM_KILLFOCUS => {
            state(|s| {
                if s.focus == Some(id) {
                    s.focus = None;
                }
            });
            emit(E_FOCUS, id, 0, 0, 0);
            dismiss_popups(0);
            lock::apply();
            0
        }
        WM_MOUSEACTIVATE if state(|s| s.windows.get(&id).is_some_and(|w| w.flags & POPUP != 0)) => {
            MA_NOACTIVATE as LRESULT
        }
        // Over the program's part of the window: its cursor, when it set one.
        WM_SETCURSOR if u32::from(l as u16) == HTCLIENT => {
            match state(|s| s.windows.get(&id).and_then(|w| w.cursor)) {
                Some(cursor) => {
                    // SAFETY: a cursor made by `make_cursor`, or 0 (hidden).
                    unsafe { SetCursor(cursor as HICON) };
                    1
                }
                // SAFETY: the default handling.
                None => unsafe { DefWindowProcW(hwnd, msg, w, l) },
            }
        }
        // The sizes the user can drag or maximise the window to.
        WM_GETMINMAXINFO => {
            // SAFETY: the default handling, which fills the structure in first.
            let done = unsafe { DefWindowProcW(hwnd, msg, w, l) };
            if let Some((flags, limits)) =
                state(|s| s.windows.get(&id).map(|w| (w.flags, w.limits)))
            {
                // SAFETY: the structure the system passes with this message.
                let info = unsafe { &mut *(l as *mut MINMAXINFO) };
                let [min_w, min_h, max_w, max_h] = limits;
                let least = outer(hwnd, flags, (min_w, min_h));
                if min_w != 0 {
                    info.ptMinTrackSize.x = least.0;
                }
                if min_h != 0 {
                    info.ptMinTrackSize.y = least.1;
                }
                let most = outer(hwnd, flags, (max_w, max_h));
                if max_w != 0 {
                    info.ptMaxTrackSize.x = most.0;
                    info.ptMaxSize.x = most.0;
                }
                if max_h != 0 {
                    info.ptMaxTrackSize.y = most.1;
                    info.ptMaxSize.y = most.1;
                }
            }
            done
        }
        WM_NCHITTEST => {
            let at = POINT {
                x: i32::from(l as u16 as i16),
                y: i32::from((l >> 16) as u16 as i16),
            };
            if shape::takes(id, hwnd, at) == Some(false) {
                HTTRANSPARENT as LRESULT
            } else {
                // SAFETY: the default handling.
                unsafe { DefWindowProcW(hwnd, msg, w, l) }
            }
        }
        WM_TIMER if w == shape::TIMER => {
            shape::follow(id, hwnd);
            0
        }
        WM_MOVE => {
            moved(id, hwnd);
            lock::apply();
            0
        }
        WM_SIZE => {
            if w as u32 != SIZE_MINIMIZED {
                configure(id, hwnd);
                shape::apply(id, hwnd);
                lock::apply();
            }
            0
        }
        WM_CLOSE => {
            emit(E_CLOSE, id, 0, 0, 0);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let surface = state(|s| s.windows.get(&id).map(|w| (w.dc, w.size)));
            // SAFETY: painting a window of this thread from its own memory DC.
            unsafe {
                let mut paint: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                if let Some((source, size)) = surface {
                    let (width, height) = (size.0 as i32, size.1 as i32);
                    let area = paint.rcPaint;
                    BitBlt(
                        dc,
                        area.left,
                        area.top,
                        area.right.min(width) - area.left,
                        area.bottom.min(height) - area.top,
                        source as _,
                        area.left,
                        area.top,
                        SRCCOPY,
                    );
                    // Where the program has not caught up with the window.
                    let black = GetStockObject(BLACK_BRUSH) as _;
                    if area.right > width {
                        let r = RECT {
                            left: width,
                            ..area
                        };
                        FillRect(dc, &r, black);
                    }
                    if area.bottom > height {
                        let r = RECT {
                            top: height,
                            ..area
                        };
                        FillRect(dc, &r, black);
                    }
                }
                EndPaint(hwnd, &paint);
            }
            0
        }
        // SAFETY: the default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cursors_are_made() {
        let pixels = vec![0x40u8; 16 * 16 * 4];
        let cursor = super::make_cursor((16, 16), (3, 40), &pixels).expect("a cursor");
        // SAFETY: the cursor just made.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(cursor as _);
        }
    }

    #[test]
    fn scancodes_become_evdev_codes() {
        assert_eq!(super::evdev(0x1e, false), Some(30));
        assert_eq!(super::evdev(0x48, true), Some(103));
        assert_eq!(super::evdev(0x38, true), Some(100));
        assert_eq!(super::evdev(0, false), None);
    }
}
