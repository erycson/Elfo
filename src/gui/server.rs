//! The compositor: a hidden process of the container that speaks Wayland to the programs. It is
//! written over the guest's own descriptors (socket, `SCM_RIGHTS`, `mmap`), so shared memory
//! works as between two Linux processes.

use super::drag::{self, Dropped};
mod dnd;
mod scale;
use super::wire::{Args, Event};
use super::x11::{self, X11};
use super::*;
use crate::files;
use crate::files::ops::AT_FDCWD;
use crate::sys::{network, wait};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

const EAGAIN: i64 = 11;
const O_NONBLOCK: u64 = 0o4000;
const O_CLOEXEC: u64 = 0o2000000;
/// Ids of the objects the compositor creates start here.
const SERVER_IDS: u32 = 0xff00_0000;
/// The type of an image, the only kind that goes through.
const IMAGE_TYPE: &str = "image/png";
/// The names of plain text, the preferred first.
const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
const AF_UNIX: u64 = 1;
const SOCK_STREAM: u64 = 1;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
/// Time between frame callbacks.
const FRAME: Duration = Duration::from_micros(16_600);
/// A client that does not read its events is dropped past this.
const MAX_QUEUED: usize = 4 << 20;

const GLOBALS: [(&str, u32); 12] = [
    ("wl_compositor", 4),
    ("wl_shm", 1),
    ("wl_seat", 5),
    ("wl_output", 2),
    ("wl_subcompositor", 1),
    ("wl_data_device_manager", 3),
    ("xdg_wm_base", 2),
    ("zxdg_decoration_manager_v1", 1),
    ("zwp_relative_pointer_manager_v1", 1),
    ("zwp_pointer_constraints_v1", 1),
    ("wp_viewporter", 1),
    ("zxdg_output_manager_v1", 2),
];

/// Creates the socket and forks the compositor. The caller is the guest's first process.
pub fn start() -> Result<(), i64> {
    // XDG_RUNTIME_DIR is the user's alone, as its specification asks (Qt warns otherwise).
    for (dir, mode) in [("/tmp", 0o1777), (RUNTIME_DIR, 0o700)] {
        let _ = files::ops::mkdir(AT_FDCWD, dir, mode);
    }
    let path = format!("{RUNTIME_DIR}/{DISPLAY}");
    let mut address = (AF_UNIX as u16).to_le_bytes().to_vec();
    address.extend_from_slice(path.as_bytes());
    address.push(0);
    let fd = network::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    if fd < 0 {
        return Err(fd);
    }
    let fd = fd as u64;
    let mut r = network::bind(fd, address.as_ptr() as u64, address.len() as u64);
    if r == 0 {
        r = network::listen(fd, 32);
    }
    if r != 0 {
        files::close(fd);
        return Err(r);
    }
    let x = X11::listen();
    if x.is_none() {
        eprintln!("elfo: --gui: no X display");
    }
    let mut process = std::ptr::null_mut();
    match crate::process::clone_hidden(&mut process) {
        0 => {
            crate::threads::register_main();
            run(fd, x)
        }
        pid => {
            if pid > 0 {
                // SAFETY: the child's handle, which nobody waits on.
                unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
            }
            files::close(fd);
            if let Some(x) = x {
                files::close(x);
            }
            if pid < 0 { Err(pid) } else { Ok(()) }
        }
    }
}

/// Shared memory of a client, mapped while a pool or buffer uses it.
struct Mapping {
    addr: u64,
    len: u64,
}

impl Mapping {
    fn new(fd: u64, len: u64) -> Option<Rc<Mapping>> {
        // Never past the end of the file: reading there would fault.
        let size = files::fstat(fd).ok()?.size;
        if len == 0 || len > size {
            return None;
        }
        // PROT_READ, MAP_SHARED.
        let addr = crate::mm::mmap(0, len, 1, 1, fd, 0);
        (addr > 0).then(|| {
            Rc::new(Mapping {
                addr: addr as u64,
                len,
            })
        })
    }

    fn bytes(&self, off: usize, len: usize) -> Option<&[u8]> {
        (off.checked_add(len)? as u64 <= self.len).then(|| {
            // SAFETY: inside the mapping, which lives as long as `self`.
            unsafe { std::slice::from_raw_parts((self.addr as usize + off) as *const u8, len) }
        })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        crate::mm::munmap(self.addr, self.len);
    }
}

#[derive(Clone)]
struct Buffer {
    map: Rc<Mapping>,
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    /// ARGB8888 (else XRGB8888).
    alpha: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Rect {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: i32,
    pub(super) h: i32,
}

impl Rect {
    pub(super) fn intersect(self, o: Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let right = self.x.saturating_add(self.w).min(o.x.saturating_add(o.w));
        let bottom = self.y.saturating_add(self.h).min(o.y.saturating_add(o.h));
        Rect {
            x,
            y,
            w: right.saturating_sub(x).max(0),
            h: bottom.saturating_sub(y).max(0),
        }
    }

    pub(super) fn union(self, o: Rect) -> Rect {
        if self.w <= 0 || self.h <= 0 {
            return o;
        }
        if o.w <= 0 || o.h <= 0 {
            return self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        let right = self.x.saturating_add(self.w).max(o.x.saturating_add(o.w));
        let bottom = self.y.saturating_add(self.h).max(o.y.saturating_add(o.h));
        Rect {
            x,
            y,
            w: right.saturating_sub(x),
            h: bottom.saturating_sub(y),
        }
    }
}

enum Role {
    None,
    Toplevel,
    Popup { parent: u32, x: i32, y: i32 },
    Subsurface { parent: u32, x: i32, y: i32 },
    Cursor,
}

/// The cursor a client set for its pointer.
#[derive(Clone, Copy, Default)]
struct Cursor {
    /// 0: hidden.
    surface: u32,
    hot: (i32, i32),
}

struct Surface {
    /// `Some(None)`: a null buffer was attached.
    attached: Option<Option<u32>>,
    damage: Rect,
    frames: Vec<u32>,
    /// The last committed content, only kept while the window is made of several surfaces.
    copy: Vec<u8>,
    size: (u32, u32),
    role: Role,
    xdg: Option<u32>,
    /// The xdg_toplevel or xdg_popup object.
    role_object: u32,
    geometry: Option<Rect>,
    children: Vec<u32>,
    window: Option<u32>,
    title: String,
    /// The smallest and largest sizes of an xdg_toplevel (0: any).
    limits: [u32; 4],
    /// The client asked for the Windows frame (xdg-decoration).
    decorated: bool,
    configured: (u32, u32),
    state: u32,
    focused: bool,
    /// Its viewport: the part of the buffer shown, and at what size.
    source: Option<scale::Source>,
    destination: Option<(u32, u32)>,
}

impl Surface {
    fn new() -> Surface {
        Surface {
            attached: None,
            damage: Rect::default(),
            frames: Vec::new(),
            copy: Vec::new(),
            size: (0, 0),
            role: Role::None,
            xdg: None,
            role_object: 0,
            geometry: None,
            children: Vec::new(),
            window: None,
            title: String::new(),
            limits: [0; 4],
            decorated: false,
            configured: (0, 0),
            state: 0,
            focused: false,
            source: None,
            destination: None,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Positioner {
    size: (i32, i32),
    anchor_rect: Rect,
    anchor: u32,
    gravity: u32,
    offset: (i32, i32),
}

/// -1, 0 or 1 on each axis of an xdg_positioner anchor or gravity.
/// The size a surface is scaled to, which a client names: no side passes 16384 and the pixels
/// stay within an 8K screen, so a commit cannot ask for a gigabyte.
fn bounded(w: i32, h: i32) -> (u32, u32) {
    const MOST: u64 = 7680 * 4320;
    let (mut w, mut h) = (w.clamp(1, 16384) as u64, h.clamp(1, 16384) as u64);
    if w * h > MOST {
        let k = (MOST as f64 / (w * h) as f64).sqrt();
        (w, h) = (
            ((w as f64 * k) as u64).max(1),
            ((h as f64 * k) as u64).max(1),
        );
    }
    (w as u32, h as u32)
}

fn direction(v: u32) -> (i32, i32) {
    let x = match v {
        3 | 5 | 6 => -1,
        4 | 7 | 8 => 1,
        _ => 0,
    };
    let y = match v {
        1 | 5 | 7 => -1,
        2 | 6 | 8 => 1,
        _ => 0,
    };
    (x, y)
}

impl Positioner {
    fn place(&self) -> Rect {
        let (ax, ay) = direction(self.anchor);
        let (gx, gy) = direction(self.gravity);
        let r = self.anchor_rect;
        let (w, h) = self.size;
        let px = r.x + r.w * (ax + 1) / 2;
        let py = r.y + r.h * (ay + 1) / 2;
        Rect {
            x: px - w * (1 - gx) / 2 + self.offset.0,
            y: py - h * (1 - gy) / 2 + self.offset.1,
            w,
            h,
        }
    }
}

enum Object {
    Compositor,
    Region,
    Surface(Box<Surface>),
    Shm,
    Pool(Rc<Mapping>, u64),
    Buffer(Buffer),
    /// The version the client asked for, which its pointers and keyboards inherit: an event of a
    /// newer one makes libwayland abort.
    Seat(u32),
    Pointer(u32),
    Keyboard,
    Output(u32),
    Subcompositor,
    Subsurface(u32),
    /// The version the client asked for.
    DataManager(u32),
    DataSource(dnd::Source),
    DataDevice(u32),
    DataOffer(Offer),
    WmBase,
    Positioner(Positioner),
    XdgSurface(u32),
    Toplevel(u32),
    Popup(u32),
    DecorationManager,
    Decoration,
    Registry,
    RelativeManager,
    RelativePointer,
    Constraints,
    /// The mouse of a surface, held still or only inside.
    Constraint {
        surface: u32,
        still: bool,
    },
    Viewporter,
    /// The part and the size a surface is shown at.
    Viewport(u32),
    /// The version the client asked for.
    OutputManager(u32),
    XdgOutput,
}

/// What a `wl_data_offer` gives.
enum Offer {
    Clipboard,
    /// What was dropped from Windows.
    Dropped(Rc<Dropped>),
    /// Of a drag between programs, at the version of its data device.
    Drag {
        version: u32,
    },
}

struct Client {
    fd: u64,
    input: Vec<u8>,
    fds: VecDeque<u64>,
    out: Vec<u8>,
    /// Descriptors to go with the next bytes sent.
    out_fds: Vec<u64>,
    objects: HashMap<u32, Object>,
    dead: bool,
    next_id: u32,
    /// The source of its selection.
    selection: u32,
    /// The window under the pointer, and the cursor last asked for.
    pointer_window: u32,
    cursor: Option<Cursor>,
}

impl Client {
    fn event(&mut self, object: u32, opcode: u16) -> Event<'_> {
        Event::new(&mut self.out, object, opcode)
    }

    /// One of its surfaces has the keyboard.
    fn focused(&self) -> bool {
        self.objects
            .values()
            .any(|o| matches!(o, Object::Surface(s) if s.focused))
    }

    fn surface(&mut self, id: u32) -> Option<&mut Surface> {
        match self.objects.get_mut(&id) {
            Some(Object::Surface(s)) => Some(s),
            _ => None,
        }
    }

    fn of_kind(&self, f: fn(&Object) -> bool) -> Vec<u32> {
        self.objects
            .iter()
            .filter(|(_, o)| f(o))
            .map(|(&id, _)| id)
            .collect()
    }

    /// Forgets an object of the client's and tells it the id is free.
    fn delete(&mut self, id: u32) {
        if self.objects.remove(&id).is_some() && id < SERVER_IDS {
            drop(self.event(1, 1).u32(id));
        }
    }

    fn protocol_error(&mut self, object: u32, code: u32, why: &str) {
        eprintln!("elfo: gui: protocol error: {why}");
        drop(self.event(1, 0).u32(object).u32(code).string(why));
        self.dead = true;
    }
}

struct Window {
    client: usize,
    surface: u32,
    /// Shared with the window server.
    pixels: *mut u8,
    view: usize,
    size: (u32, u32),
}

/// Data on its way from a client to the clipboard.
struct Incoming {
    client: usize,
    fd: u64,
    image: bool,
    /// `CLIPBOARD`, `EXPORT` or `BRIDGE`.
    purpose: u8,
    /// The request of the X server, of a `BRIDGE`.
    token: u32,
    data: Vec<u8>,
}

impl Incoming {
    const CLIPBOARD: u8 = 0;
    /// Of a drag that left the windows.
    const EXPORT: u8 = 1;
    /// For an X program that reads a Wayland drag.
    const BRIDGE: u8 = 2;
}

/// Data on its way from the clipboard to a client.
struct Outgoing {
    fd: u64,
    data: Vec<u8>,
    at: usize,
}

struct Server {
    /// The X server, for the programs that do not speak Wayland.
    x11: Option<X11>,
    incoming: Vec<Incoming>,
    drag: Option<dnd::Drag>,
    /// The source of the last drag.
    dragged: Option<dnd::Dragged>,
    /// The Wayland window under an X drag, and the place in it.
    pointed: (u32, i32, i32),
    /// Where the data of an X drag goes, by the number of the request.
    x_reads: HashMap<u32, u64>,
    x_token: u32,
    outgoing: Vec<Outgoing>,
    /// What the clipboard of Windows holds: `CLIP_TEXT` and `CLIP_IMAGE`.
    clipboard: u32,
    /// The windows whose mouse the window server was told is held, and how.
    locks: HashMap<u32, u32>,
    /// The text and the image already taken from the client that copies.
    taken: (Vec<u8>, Vec<u8>),
    clients: Vec<Option<Client>>,
    windows: HashMap<u32, Window>,
    next_window: u32,
    keymap: Vec<u8>,
    screen: (u32, u32),
    serial: u32,
    /// (client, callback) waiting for the next frame.
    callbacks: Vec<(usize, u32)>,
    last_frame: Instant,
    started: Instant,
}

fn call(request: &[u8]) -> Option<Vec<u8>> {
    crate::hostfs::gui(request).ok()
}

pub(super) fn request(code: u8, words: &[u32], tail: &[u8]) -> Option<Vec<u8>> {
    let mut m = vec![code];
    for w in words {
        m.extend_from_slice(&w.to_le_bytes());
    }
    m.extend_from_slice(tail);
    call(&m)
}

fn poll_entry(fd: u64, events: u16) -> [u8; 8] {
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&(fd as i32).to_le_bytes());
    p[4..6].copy_from_slice(&events.to_le_bytes());
    p
}

/// The compositor process. Ends with the container.
fn run(listener: u64, x_listener: Option<u64>) -> ! {
    // The program's standard input and output are not ours to keep open.
    let null = files::open_at(AT_FDCWD, "/dev/null", 2, 0);
    if let Ok(null) = u64::try_from(null) {
        files::dup2(null, 0);
        files::dup2(null, 1);
    }
    let Some(Opened {
        events,
        screen,
        keymap,
        keysyms,
    }) = open_server()
    else {
        eprintln!("elfo: gui: no window server");
        crate::process::exit(1)
    };
    let mut server = Server {
        x11: x_listener.map(|fd| X11::new(fd, screen, keysyms)),
        incoming: Vec::new(),
        drag: None,
        dragged: None,
        pointed: (0, 0, 0),
        x_reads: HashMap::new(),
        x_token: 0,
        outgoing: Vec::new(),
        clipboard: 0,
        locks: HashMap::new(),
        taken: Default::default(),
        clients: Vec::new(),
        windows: HashMap::new(),
        next_window: 1,
        keymap,
        screen,
        serial: 0,
        callbacks: Vec::new(),
        last_frame: Instant::now(),
        started: Instant::now(),
    };
    let mut input = Vec::new();
    loop {
        let mut polls = poll_entry(listener, POLLIN).to_vec();
        polls.extend_from_slice(&poll_entry(events, POLLIN));
        let mut owners = Vec::new();
        for (i, c) in server.clients.iter().enumerate() {
            if let Some(c) = c {
                let want = if c.out.is_empty() {
                    POLLIN
                } else {
                    POLLIN | POLLOUT
                };
                polls.extend_from_slice(&poll_entry(c.fd, want));
                owners.push(i);
            }
        }
        let transfers = polls.len() / 8;
        let (incoming, outgoing) = (server.incoming.len(), server.outgoing.len());
        for t in &server.incoming {
            polls.extend_from_slice(&poll_entry(t.fd, POLLIN));
        }
        for t in &server.outgoing {
            polls.extend_from_slice(&poll_entry(t.fd, POLLOUT));
        }
        // The X server's socket and clients come last.
        let x_from = polls.len() / 8;
        let mut x_owners = Vec::new();
        if let Some(x) = &server.x11 {
            polls.extend_from_slice(&poll_entry(x.listener, POLLIN));
            for (i, fd, writing) in x.descriptors() {
                let want = if writing { POLLIN | POLLOUT } else { POLLIN };
                polls.extend_from_slice(&poll_entry(fd, want));
                x_owners.push(i);
            }
        }
        // Until the next frame is due, else until something happens. (The loader looks at the
        // events pipe every millisecond, and every 10 once a second has passed in silence.)
        let mut wait_ms = if server.callbacks.is_empty() {
            u64::MAX
        } else {
            FRAME
                .saturating_sub(server.last_frame.elapsed())
                .as_millis() as u64
                + 1
        };
        if let Some(due) = server.x11.as_ref().and_then(X11::due) {
            wait_ms = wait_ms.min(due.as_millis() as u64 + 1);
        }
        wait::poll(polls.as_mut_ptr() as u64, polls.len() as u64 / 8, wait_ms);
        let ready = |i: usize| u16::from_le_bytes([polls[i * 8 + 6], polls[i * 8 + 7]]);

        if ready(0) != 0 {
            server.accept(listener);
        }
        // Whatever the window server sent.
        // (Read only when ready: the descriptor blocks.)
        if ready(1) != 0 {
            let mut chunk = [0u8; 4096];
            let n = files::read(events, &mut chunk);
            if n <= 0 {
                crate::process::exit(0)
            }
            input.extend_from_slice(&chunk[..n as usize]);
        }
        let whole = input.len() / EVENT_SIZE * EVENT_SIZE;
        for record in input[..whole].as_chunks::<EVENT_SIZE>().0 {
            let w: Vec<u32> = record
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect();
            server.host_event(w[0], w[1], w[2] as i32, w[3] as i32, w[4]);
        }
        input.drain(..whole);

        // Before the clients, whose requests add and remove transfers.
        let ready_transfers: Vec<bool> = (transfers..transfers + incoming + outgoing)
            .map(|k| ready(k) != 0)
            .collect();
        server.transfer(&ready_transfers, incoming);
        for (at, &i) in owners.iter().enumerate() {
            if ready(at + 2) & !POLLOUT != 0 {
                server.read_client(i);
            }
        }
        if let Some(x) = &mut server.x11 {
            for (at, &i) in x_owners.iter().enumerate() {
                if ready(x_from + 1 + at) & !POLLOUT != 0 {
                    x.read(i);
                }
            }
            if ready(x_from) != 0 {
                x.accept();
            }
            x.present();
            x.flush();
            // What an X program copied is now the clipboard of Windows.
            if x.take_copied() {
                // What it holds comes with the notice of the change.
                server.clipboard = x.clipboard_kinds();
                server.offer_to_focused();
            }
        }
        server.bridge();
        if let Some(x) = &mut server.x11 {
            x.flush();
        }
        server.update_locks();
        if server.last_frame.elapsed() >= FRAME && !server.callbacks.is_empty() {
            server.frame();
        }
        for i in 0..server.clients.len() {
            server.flush(i);
        }
    }
}

/// What the window server gives at the start.
struct Opened {
    events: u64,
    screen: (u32, u32),
    keymap: Vec<u8>,
    keysyms: Vec<u32>,
}

fn open_server() -> Option<Opened> {
    use std::os::windows::io::FromRawHandle;
    let r = request(OPEN, &[], &[])?;
    let handle = u64::from_le_bytes(r.get(..8)?.try_into().ok()?);
    let word = |at: usize| Some(u32::from_le_bytes(r.get(at..at + 4)?.try_into().ok()?));
    let screen = (word(8)?, word(12)?);
    let end = 20 + word(16)? as usize;
    let keymap = r.get(20..end)?.to_vec();
    let keysyms = r
        .get(end..)?
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    // SAFETY: a pipe handle the broker duplicated into this process.
    let pipe = unsafe { std::fs::File::from_raw_handle(handle as usize as _) };
    let fd = u64::try_from(files::adopt(pipe, false)).ok()?;
    Some(Opened {
        events: fd,
        screen,
        keymap,
        keysyms,
    })
}

impl Server {
    /// The mouse of a held window moved.
    fn relative(&mut self, window: u32, dx: i32, dy: i32) {
        if window >= x11::HOST_IDS {
            if let Some(x) = &mut self.x11 {
                x.relative(dx, dy);
            }
            return;
        }
        let Some(w) = self.windows.get(&window) else {
            return;
        };
        let micros = self.started.elapsed().as_micros() as u64;
        let Some(c) = self.clients[w.client].as_mut() else {
            return;
        };
        let pointers = c.of_kind(|o| matches!(o, Object::RelativePointer));
        for p in pointers {
            // Accelerated and not: the movement of the mouse itself for both.
            drop(
                c.event(p, 0)
                    .u32((micros >> 32) as u32)
                    .u32(micros as u32)
                    .fixed(dx)
                    .fixed(dy)
                    .fixed(dx)
                    .fixed(dy),
            );
        }
        for p in c.of_kind(|o| matches!(o, Object::Pointer(5..))) {
            drop(c.event(p, 5));
        }
    }

    /// Tells the window server how the programs hold the mouse, when that changes.
    fn update_locks(&mut self) {
        let mut held = self.x11.as_ref().map(X11::locks).unwrap_or_default();
        for (i, c) in self.clients.iter().enumerate() {
            let Some(c) = c else {
                continue;
            };
            for o in c.objects.values() {
                let &Object::Constraint { surface, still } = o else {
                    continue;
                };
                let of = |w: &&Window| w.client == i && w.surface == surface;
                if let Some((&id, _)) = self.windows.iter().find(|(_, w)| of(w)) {
                    let mode = if still { LOCK_STILL } else { LOCK_INSIDE };
                    held.insert(id, mode);
                }
            }
        }
        if held == self.locks {
            return;
        }
        for &id in self.locks.keys().filter(|id| !held.contains_key(id)) {
            request(POINTER_LOCK, &[id, LOCK_FREE], &[]);
        }
        for (&id, &mode) in &held {
            if self.locks.get(&id) != Some(&mode) {
                request(POINTER_LOCK, &[id, mode], &[]);
            }
        }
        self.locks = held;
    }

    fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    fn accept(&mut self, listener: u64) {
        let fd = network::accept(listener, 0, 0, SOCK_NONBLOCK | SOCK_CLOEXEC);
        if fd < 0 {
            return;
        }
        // Programs of a desktop belong inside it: refused here, toolkits go to X11.
        if self.x11.as_ref().is_some_and(X11::desktop) {
            crate::files::close(fd as u64);
            return;
        }
        let client = Client {
            fd: fd as u64,
            input: Vec::new(),
            fds: VecDeque::new(),
            out: Vec::new(),
            out_fds: Vec::new(),
            objects: HashMap::new(),
            dead: false,
            next_id: SERVER_IDS,
            selection: 0,
            pointer_window: 0,
            cursor: None,
        };
        match self.clients.iter_mut().find(|c| c.is_none()) {
            Some(slot) => *slot = Some(client),
            None => self.clients.push(Some(client)),
        }
    }

    fn drop_client(&mut self, i: usize) {
        self.forget_drags(i);
        let gone: Vec<u32> = self
            .windows
            .iter()
            .filter(|(_, w)| w.client == i)
            .map(|(&id, _)| id)
            .collect();
        for id in gone {
            self.close_window(id);
        }
        self.callbacks.retain(|c| c.0 != i);
        self.abandon_incoming(i);
        if let Some(c) = self.clients[i].take() {
            for fd in c.fds {
                files::close(fd);
            }
            files::close(c.fd);
        }
    }

    fn read_client(&mut self, i: usize) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let mut data = [0u8; 4096];
        let mut control = [0u64; 32];
        let iov = [data.as_mut_ptr() as u64, data.len() as u64];
        let mut msg = [
            0u64,
            0,
            iov.as_ptr() as u64,
            1,
            control.as_mut_ptr() as u64,
            std::mem::size_of_val(&control) as u64,
            0,
        ];
        let n = network::recvmsg(
            c.fd,
            msg.as_mut_ptr() as u64,
            MSG_DONTWAIT | MSG_CMSG_CLOEXEC,
        );
        if n == -EAGAIN {
            return;
        }
        if n <= 0 {
            self.drop_client(i);
            return;
        }
        // Control messages: length, level, type, data, aligned to 8.
        let used = (msg[5] as usize).min(std::mem::size_of_val(&control));
        let words: Vec<u32> = control
            .iter()
            .flat_map(|&w| [w as u32, (w >> 32) as u32])
            .collect();
        let mut at = 0;
        while at + 16 <= used {
            let len = words[at / 4] as usize;
            if len < 16 || at + len > used {
                break;
            }
            if words[at / 4 + 2] as i32 == SOL_SOCKET && words[at / 4 + 3] as i32 == SCM_RIGHTS {
                for k in 0..(len - 16) / 4 {
                    c.fds.push_back(u64::from(words[at / 4 + 4 + k]));
                }
            }
            at += len.div_ceil(8) * 8;
        }
        c.input.extend_from_slice(&data[..n as usize]);
        loop {
            let Some(c) = self.clients[i].as_mut() else {
                return;
            };
            if c.dead || c.input.len() < 8 {
                break;
            }
            let object = u32::from_le_bytes(c.input[0..4].try_into().expect("4 bytes"));
            let head = u32::from_le_bytes(c.input[4..8].try_into().expect("4 bytes"));
            let (size, opcode) = ((head >> 16) as usize, head as u16);
            if size < 8 || !size.is_multiple_of(4) {
                c.protocol_error(object, 1, "bad message size");
                break;
            }
            if c.input.len() < size {
                break;
            }
            let body: Vec<u8> = c.input.drain(..size).skip(8).collect();
            self.handle(i, object, opcode, &mut Args::new(&body));
        }
        if self.clients[i].as_ref().is_some_and(|c| c.dead) {
            self.flush(i);
            self.drop_client(i);
        }
    }

    fn flush(&mut self, i: usize) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        while !c.out.is_empty() {
            let iov = [c.out.as_ptr() as u64, c.out.len() as u64];
            let mut control = [0u64; 8];
            let fds = c.out_fds.len().min(8);
            let mut length = 0;
            if fds != 0 {
                length = 16 + fds * 4;
                control[0] = length as u64;
                control[1] = SOL_SOCKET as u64 | (SCM_RIGHTS as u64) << 32;
                for (k, &fd) in c.out_fds[..fds].iter().enumerate() {
                    control[2 + k / 2] |= (fd & 0xffff_ffff) << (32 * (k % 2));
                }
            }
            let msg = [
                0u64,
                0,
                iov.as_ptr() as u64,
                1,
                if fds == 0 { 0 } else { control.as_ptr() as u64 },
                length.div_ceil(8) as u64 * 8,
                0,
            ];
            let n = network::sendmsg(c.fd, msg.as_ptr() as u64, MSG_DONTWAIT | MSG_NOSIGNAL);
            if n == -EAGAIN {
                break;
            }
            if n <= 0 {
                c.dead = true;
                break;
            }
            for fd in c.out_fds.drain(..fds) {
                files::close(fd);
            }
            c.out.drain(..n as usize);
        }
        if c.dead || c.out.len() > MAX_QUEUED {
            self.drop_client(i);
        }
    }

    fn frame(&mut self) {
        self.last_frame = Instant::now();
        let time = self.now();
        for (i, callback) in std::mem::take(&mut self.callbacks) {
            if let Some(c) = self.clients[i].as_mut() {
                drop(c.event(callback, 0).u32(time));
                c.delete(callback);
            }
        }
    }

    // ───────────── requests ─────────────

    fn handle(&mut self, i: usize, id: u32, op: u16, a: &mut Args<'_>) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        if id == 1 {
            match op {
                // sync
                0 => {
                    let callback = a.u32();
                    let serial = self.serial;
                    drop(c.event(callback, 0).u32(serial));
                    drop(c.event(1, 1).u32(callback));
                }
                // get_registry
                1 => {
                    let registry = a.u32();
                    c.objects.insert(registry, Object::Registry);
                    for (k, (name, version)) in GLOBALS.iter().enumerate() {
                        drop(
                            c.event(registry, 0)
                                .u32(k as u32 + 1)
                                .string(name)
                                .u32(*version),
                        );
                    }
                }
                _ => c.protocol_error(id, 1, "bad wl_display request"),
            }
            return;
        }
        let Some(object) = c.objects.get_mut(&id) else {
            c.protocol_error(id, 0, "no such object");
            return;
        };
        match object {
            Object::Registry => {
                let _name = a.u32();
                let interface = a.string();
                let version = a.u32();
                let new = a.u32();
                self.bind(i, interface, version, new);
            }
            Object::Compositor => {
                let new = a.u32();
                let object = if op == 0 {
                    Object::Surface(Box::new(Surface::new()))
                } else {
                    Object::Region
                };
                c.objects.insert(new, object);
            }
            Object::Surface(_) => self.surface_request(i, id, op, a),
            Object::Shm => {
                if op == 0 {
                    let new = a.u32();
                    let size = a.i32();
                    let Some(fd) = c.fds.pop_front() else {
                        c.protocol_error(id, 1, "create_pool without a descriptor");
                        return;
                    };
                    match Mapping::new(fd, size.max(0) as u64) {
                        Some(map) => {
                            c.objects.insert(new, Object::Pool(map, fd));
                        }
                        None => {
                            files::close(fd);
                            c.protocol_error(id, 1, "cannot map the pool");
                        }
                    }
                }
            }
            Object::Pool(map, fd) => match op {
                0 => {
                    let new = a.u32();
                    let (offset, w, h, stride) = (a.i32(), a.i32(), a.i32(), a.i32());
                    let format = a.u32();
                    let fits = offset >= 0
                        && w > 0
                        && h > 0
                        && w <= 16384
                        && h <= 16384
                        && stride >= w * 4
                        && offset as u64 + stride as u64 * h as u64 <= map.len;
                    if !fits || format > 1 {
                        c.protocol_error(id, 0, "bad buffer");
                        return;
                    }
                    let buffer = Buffer {
                        map: map.clone(),
                        offset: offset as usize,
                        width: w as u32,
                        height: h as u32,
                        stride: stride as usize,
                        alpha: format == 0,
                    };
                    c.objects.insert(new, Object::Buffer(buffer));
                }
                1 => {
                    files::close(*fd);
                    c.delete(id);
                }
                2 => {
                    let size = a.i32().max(0) as u64;
                    match Mapping::new(*fd, size) {
                        Some(new) => *map = new,
                        None => c.protocol_error(id, 1, "cannot grow the pool"),
                    }
                }
                _ => {}
            },
            Object::Buffer(_) | Object::Region => {
                // destroy (region add and subtract change nothing here).
                if op == 0 {
                    c.delete(id);
                }
            }
            Object::DataSource(source) => match op {
                0 => source.types.push(a.string().to_string()),
                2 => source.actions = a.u32(),
                1 => {
                    if c.selection == id {
                        c.selection = 0;
                    }
                    c.delete(id);
                }
                _ => {}
            },
            &mut Object::DataOffer(Offer::Drag { version }) => {
                self.drag_offer(i, id, op, a, version)
            }
            Object::DataOffer(offer) => match op {
                // receive
                1 => {
                    let kind = a.string();
                    let dropped = match offer {
                        Offer::Dropped(d) => Some(d.clone()),
                        _ => None,
                    };
                    if let Some(fd) = c.fds.pop_front() {
                        match dropped {
                            Some(d) => {
                                let data = d.get(kind).unwrap_or_default().to_vec();
                                self.send(fd, data);
                            }
                            None => self.paste(fd, kind == IMAGE_TYPE),
                        }
                    }
                }
                2 => c.delete(id),
                _ => {}
            },
            &mut Object::Seat(version) => match op {
                0 | 1 => {
                    let new = a.u32();
                    if op == 0 {
                        c.objects.insert(new, Object::Pointer(version));
                    } else {
                        c.objects.insert(new, Object::Keyboard);
                        self.send_keymap(i, new, version);
                    }
                }
                3 => c.delete(id),
                _ => {}
            },
            Object::Pointer(_) => match op {
                0 => {
                    let _serial = a.u32();
                    let surface = a.u32();
                    let hot = (a.i32(), a.i32());
                    if let Some(s) = c.surface(surface) {
                        s.role = Role::Cursor;
                    }
                    c.cursor = Some(Cursor { surface, hot });
                    self.show_cursor(i);
                }
                1 => c.delete(id),
                _ => {}
            },
            Object::Keyboard | Object::Output(_) => c.delete(id),
            Object::Subcompositor => match op {
                0 => c.delete(id),
                _ => {
                    let new = a.u32();
                    let (child, parent) = (a.u32(), a.u32());
                    if let Some(s) = c.surface(child) {
                        s.role = Role::Subsurface { parent, x: 0, y: 0 };
                        c.objects.insert(new, Object::Subsurface(child));
                        if let Some(p) = c.surface(parent) {
                            p.children.push(child);
                        }
                    }
                }
            },
            Object::Subsurface(child) => {
                let child = *child;
                match op {
                    0 => {
                        self.unmap(i, child);
                        if let Some(c) = self.clients[i].as_mut() {
                            c.delete(id);
                        }
                    }
                    1 => {
                        let (nx, ny) = (a.i32(), a.i32());
                        if let Some(Surface {
                            role: Role::Subsurface { x, y, .. },
                            ..
                        }) = c.surface(child)
                        {
                            (*x, *y) = (nx, ny);
                        }
                    }
                    _ => {}
                }
            }
            &mut Object::DataManager(version) => {
                let new = a.u32();
                if op == 0 {
                    let source = dnd::Source {
                        version,
                        ..Default::default()
                    };
                    c.objects.insert(new, Object::DataSource(source));
                } else {
                    c.objects.insert(new, Object::DataDevice(version));
                    if c.focused() {
                        offer(c, new, self.clipboard);
                    }
                }
            }
            Object::DataDevice(_) => match op {
                0 => {
                    let (source, _origin, icon) = (a.u32(), a.u32(), a.u32());
                    self.start_drag(i, source, icon);
                }
                // set_selection
                1 => {
                    let source = a.u32();
                    self.copy(i, source);
                }
                2 => c.delete(id),
                _ => {}
            },
            Object::WmBase => match op {
                0 => c.delete(id),
                1 => {
                    let new = a.u32();
                    c.objects
                        .insert(new, Object::Positioner(Positioner::default()));
                }
                2 => {
                    let (new, surface) = (a.u32(), a.u32());
                    if let Some(s) = c.surface(surface) {
                        s.xdg = Some(new);
                        c.objects.insert(new, Object::XdgSurface(surface));
                    }
                }
                _ => {}
            },
            Object::Positioner(p) => match op {
                0 => c.delete(id),
                1 => p.size = (a.i32(), a.i32()),
                2 => {
                    p.anchor_rect = Rect {
                        x: a.i32(),
                        y: a.i32(),
                        w: a.i32(),
                        h: a.i32(),
                    }
                }
                3 => p.anchor = a.u32(),
                4 => p.gravity = a.u32(),
                6 => p.offset = (a.i32(), a.i32()),
                _ => {}
            },
            Object::XdgSurface(surface) => {
                let surface = *surface;
                match op {
                    0 => c.delete(id),
                    1 => {
                        let new = a.u32();
                        if let Some(s) = c.surface(surface) {
                            s.role = Role::Toplevel;
                            s.role_object = new;
                            c.objects.insert(new, Object::Toplevel(surface));
                        }
                    }
                    2 => {
                        let (new, parent, positioner) = (a.u32(), a.u32(), a.u32());
                        let at = match c.objects.get(&positioner) {
                            Some(Object::Positioner(p)) => p.place(),
                            _ => Rect::default(),
                        };
                        let parent = match c.objects.get(&parent) {
                            Some(Object::XdgSurface(s)) => *s,
                            _ => 0,
                        };
                        if let Some(s) = c.surface(surface) {
                            s.role = Role::Popup {
                                parent,
                                x: at.x,
                                y: at.y,
                            };
                            s.role_object = new;
                            s.configured = (at.w.max(1) as u32, at.h.max(1) as u32);
                            c.objects.insert(new, Object::Popup(surface));
                        }
                    }
                    3 => {
                        let r = Rect {
                            x: a.i32(),
                            y: a.i32(),
                            w: a.i32(),
                            h: a.i32(),
                        };
                        if let Some(s) = c.surface(surface) {
                            s.geometry = (r.w > 0 && r.h > 0).then_some(r);
                        }
                    }
                    _ => {}
                }
            }
            Object::Toplevel(surface) | Object::Popup(surface) => {
                let surface = *surface;
                let popup = matches!(c.objects.get(&id), Some(Object::Popup(_)));
                if op == 0 {
                    self.unmap(i, surface);
                    if let Some(c) = self.clients[i].as_mut() {
                        if let Some(s) = c.surface(surface) {
                            s.role = Role::None;
                        }
                        c.delete(id);
                    }
                    return;
                }
                if popup {
                    return;
                }
                let Some(s) = c.surface(surface) else {
                    return;
                };
                let window = s.window;
                let action = match op {
                    2 => {
                        s.title = a.string().to_string();
                        if let Some(w) = window {
                            request(TITLE, &[w], s.title.as_bytes());
                        }
                        None
                    }
                    5 => Some(MOVE),
                    // set_max_size, set_min_size
                    7 | 8 => {
                        let at = if op == 8 { 0 } else { 2 };
                        s.limits[at] = a.u32();
                        s.limits[at + 1] = a.u32();
                        if let Some(w) = window {
                            send_limits(w, s.limits);
                        }
                        None
                    }
                    6 => {
                        let (_seat, _serial) = (a.u32(), a.u32());
                        Some(RESIZE + a.u32().min(10))
                    }
                    9 => Some(MAXIMIZE),
                    10 => Some(RESTORE),
                    11 => Some(FULLSCREEN),
                    12 => Some(RESTORE),
                    13 => Some(MINIMIZE),
                    _ => None,
                };
                if let (Some(action), Some(w)) = (action, window) {
                    request(ACTION, &[w, action], &[]);
                }
            }
            Object::DecorationManager => match op {
                0 => c.delete(id),
                _ => {
                    let (new, toplevel) = (a.u32(), a.u32());
                    let Some(&Object::Toplevel(surface)) = c.objects.get(&toplevel) else {
                        return;
                    };
                    c.objects.insert(new, Object::Decoration);
                    if let Some(s) = c.surface(surface) {
                        s.decorated = true;
                    }
                    // server_side
                    drop(c.event(new, 0).u32(2));
                }
            },
            Object::RelativeManager => match op {
                0 => c.delete(id),
                _ => {
                    let new = a.u32();
                    c.objects.insert(new, Object::RelativePointer);
                }
            },
            Object::Constraints => match op {
                0 => c.delete(id),
                // lock_pointer and confine_pointer: held at once, while the window has the
                // keyboard.
                _ => {
                    let (new, surface) = (a.u32(), a.u32());
                    let still = op == 1;
                    c.objects.insert(new, Object::Constraint { surface, still });
                    drop(c.event(new, 0));
                }
            },
            // Hints and regions change nothing: the whole surface is where the pointer is.
            Object::RelativePointer | Object::Constraint { .. } => {
                if op == 0 {
                    c.delete(id);
                }
            }
            Object::Viewporter => match op {
                0 => c.delete(id),
                _ => {
                    let (new, surface) = (a.u32(), a.u32());
                    c.objects.insert(new, Object::Viewport(surface));
                }
            },
            &mut Object::Viewport(surface) => {
                let values = match op {
                    0 => {
                        c.delete(id);
                        None
                    }
                    1 => Some([a.i32(), a.i32(), a.i32(), a.i32()]),
                    _ => Some([a.i32(), a.i32(), 0, 0]),
                };
                let Some(s) = c.surface(surface) else {
                    return;
                };
                match (op, values) {
                    // set_source: all -1 takes it away.
                    (1, Some(v)) => s.source = (v != [-256; 4]).then_some(v),
                    // set_destination: -1 by -1 takes it away.
                    (2, Some([w, h, ..])) => {
                        let set = w > 0 && h > 0;
                        s.destination = set.then(|| bounded(w, h));
                    }
                    _ => (s.source, s.destination) = (None, None),
                }
            }
            &mut Object::OutputManager(version) => match op {
                0 => c.delete(id),
                _ => {
                    let new = a.u32();
                    c.objects.insert(new, Object::XdgOutput);
                    drop(c.event(new, 0).i32(0).i32(0));
                    drop(c.event(new, 1).u32(self.screen.0).u32(self.screen.1));
                    if version >= 2 {
                        drop(c.event(new, 3).string("elfo-0"));
                    }
                    drop(c.event(new, 2));
                }
            },
            Object::XdgOutput => {
                if op == 0 {
                    c.delete(id);
                }
            }
            Object::Decoration => match op {
                0 => c.delete(id),
                // Whatever the client prefers, the frame stays Windows'.
                _ => drop(c.event(id, 0).u32(2)),
            },
        }
    }

    fn bind(&mut self, i: usize, interface: &str, version: u32, new: u32) {
        let screen = self.screen;
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let object = match interface {
            "wl_compositor" => Object::Compositor,
            "wl_shm" => {
                drop(c.event(new, 0).u32(0));
                drop(c.event(new, 0).u32(1));
                Object::Shm
            }
            "wl_seat" => {
                drop(c.event(new, 0).u32(3));
                if version >= 2 {
                    drop(c.event(new, 1).string("seat0"));
                }
                Object::Seat(version)
            }
            "wl_output" => {
                let (w, h) = screen;
                // Position, physical size (at 96 dpi), subpixel, make, model, transform.
                drop(
                    c.event(new, 0)
                        .i32(0)
                        .i32(0)
                        .u32(w * 254 / 960)
                        .u32(h * 254 / 960)
                        .u32(0)
                        .string("Elfo")
                        .string("Windows")
                        .u32(0),
                );
                // Current and preferred mode, 60 Hz.
                drop(c.event(new, 1).u32(3).u32(w).u32(h).u32(60_000));
                if version >= 2 {
                    drop(c.event(new, 3).u32(1));
                    drop(c.event(new, 2));
                }
                Object::Output(version)
            }
            "wl_subcompositor" => Object::Subcompositor,
            "wl_data_device_manager" => Object::DataManager(version),
            "xdg_wm_base" => Object::WmBase,
            "zxdg_decoration_manager_v1" => Object::DecorationManager,
            "zwp_relative_pointer_manager_v1" => Object::RelativeManager,
            "zwp_pointer_constraints_v1" => Object::Constraints,
            "wp_viewporter" => Object::Viewporter,
            "zxdg_output_manager_v1" => Object::OutputManager(version),
            _ => {
                c.protocol_error(new, 0, "no such global");
                return;
            }
        };
        c.objects.insert(new, object);
    }

    fn send_keymap(&mut self, i: usize, keyboard: u32, version: u32) {
        let fd = files::memfd("keymap", true, false);
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let Ok(fd) = u64::try_from(fd) else {
            return;
        };
        files::write(fd, &self.keymap);
        files::write(fd, &[0]);
        c.out_fds.push(fd);
        // XKB_V1
        drop(
            c.event(keyboard, 0)
                .u32(1)
                .u32(self.keymap.len() as u32 + 1),
        );
        // repeat_info: rate and delay.
        if version >= 4 {
            drop(c.event(keyboard, 5).i32(33).i32(500));
        }
        // The descriptor goes with the bytes that are queued now.
        self.flush(i);
    }

    fn surface_request(&mut self, i: usize, id: u32, op: u16, a: &mut Args<'_>) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        if op == 0 {
            self.unmap(i, id);
            if let Some(c) = self.clients[i].as_mut() {
                c.delete(id);
            }
            return;
        }
        match op {
            // frame
            3 => {
                let callback = a.u32();
                if let Some(s) = c.surface(id) {
                    s.frames.push(callback);
                }
            }
            6 => self.commit(i, id),
            _ => {
                let Some(s) = c.surface(id) else {
                    return;
                };
                match op {
                    1 => {
                        let buffer = a.u32();
                        s.attached = Some((buffer != 0).then_some(buffer));
                    }
                    // damage and damage_buffer (the scale is 1: the same coordinates).
                    2 | 9 => {
                        let r = Rect {
                            x: a.i32(),
                            y: a.i32(),
                            w: a.i32(),
                            h: a.i32(),
                        };
                        s.damage = s.damage.union(r);
                    }
                    _ => {}
                }
            }
        }
    }

    /// The surface whose window shows `id`.
    fn root_of(c: &mut Client, mut id: u32) -> u32 {
        for _ in 0..32 {
            match c.surface(id) {
                Some(Surface {
                    role: Role::Subsurface { parent, .. },
                    ..
                }) => id = *parent,
                _ => break,
            }
        }
        id
    }

    fn close_window(&mut self, window: u32) {
        let Some(w) = self.windows.remove(&window) else {
            return;
        };
        request(DESTROY, &[window], &[]);
        unmap_view(w.view);
    }

    /// Gives Windows the cursor of the client, over the window the pointer is on.
    fn show_cursor(&mut self, i: usize) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let (window, Some(cursor)) = (c.pointer_window, c.cursor) else {
            return;
        };
        if window == 0 {
            return;
        }
        if cursor.surface == 0 {
            request(CURSOR, &[window, 0, 0, 0, 0], &[]);
            return;
        }
        if let Some(s) = c.surface(cursor.surface) {
            let (w, h) = s.size;
            if w > 0 && s.copy.len() == w as usize * h as usize * 4 {
                let words = [window, w, h, cursor.hot.0 as u32, cursor.hot.1 as u32];
                request(CURSOR, &words, &s.copy);
            }
        }
    }

    // ───────────── clipboard ─────────────

    /// A client took the selection: its text and its image are asked for at once and go to
    /// Windows.
    fn copy(&mut self, i: usize, source: u32) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let old = std::mem::replace(&mut c.selection, source);
        if old != source && matches!(c.objects.get(&old), Some(Object::DataSource(_))) {
            // cancelled
            drop(c.event(old, 2));
        }
        let Some(Object::DataSource(s)) = c.objects.get(&source) else {
            return;
        };
        let text = TEXT_TYPES.iter().find(|&&t| s.types.iter().any(|o| o == t));
        let image = s.types.iter().any(|o| o == IMAGE_TYPE);
        let wanted: Vec<(&str, bool)> = text
            .map(|&t| (t, false))
            .into_iter()
            .chain(image.then_some((IMAGE_TYPE, true)))
            .collect();
        self.abandon_incoming(i);
        self.taken = Default::default();
        for (kind, image) in wanted {
            let Some(c) = self.clients[i].as_mut() else {
                return;
            };
            let Ok((read, write)) = files::create_pipe(O_CLOEXEC) else {
                return;
            };
            files::setfl(read, O_NONBLOCK);
            // send
            drop(c.event(source, 1).string(kind));
            c.out_fds.push(write);
            self.incoming.push(Incoming {
                client: i,
                fd: read,
                image,
                purpose: Incoming::CLIPBOARD,
                token: 0,
                data: Vec::new(),
            });
            // The descriptor goes with the bytes that are queued now.
            self.flush(i);
        }
    }

    fn abandon_incoming(&mut self, client: usize) {
        self.incoming.retain(|t| {
            if t.client == client {
                files::close(t.fd);
            }
            t.client != client
        });
    }

    /// A client asked for the clipboard: it is written to the descriptor it gave.
    fn paste(&mut self, fd: u64, image: bool) {
        let data = request(CLIPBOARD_GET, &[u32::from(image)], &[]).unwrap_or_default();
        self.send(fd, data);
    }

    /// Writes `data` to a client as it reads.
    fn send(&mut self, fd: u64, data: Vec<u8>) {
        files::setfl(fd, O_NONBLOCK);
        self.outgoing.push(Outgoing { fd, data, at: 0 });
    }

    /// Drops at a place of the surface, with the server as the source of the drag.
    fn drop_on(&mut self, i: usize, surface: u32, at: (i32, i32), dropped: Dropped) {
        let dropped = Rc::new(dropped);
        let time = self.now();
        let serial = self.next_serial();
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let devices: Vec<(u32, u32)> = c
            .objects
            .iter()
            .filter_map(|(&id, o)| match o {
                &Object::DataDevice(version) => Some((id, version)),
                _ => None,
            })
            .collect();
        for (device, version) in devices {
            let id = c.next_id;
            c.next_id += 1;
            let offer = Offer::Dropped(dropped.clone());
            c.objects.insert(id, Object::DataOffer(offer));
            drop(c.event(device, 0).u32(id));
            for t in dropped.types() {
                drop(c.event(id, 0).string(t));
            }
            // Copy is what can be done, said from version 3 on.
            if version >= 3 {
                drop(c.event(id, 1).u32(1));
            }
            drop(
                c.event(device, 1)
                    .u32(serial)
                    .u32(surface)
                    .fixed(at.0)
                    .fixed(at.1)
                    .u32(id),
            );
            if version >= 3 {
                drop(c.event(id, 2).u32(1));
            }
            drop(c.event(device, 3).u32(time).fixed(at.0).fixed(at.1));
            drop(c.event(device, 4));
            drop(c.event(device, 2));
        }
    }

    /// Moves what the ready transfers allow: `ready` has the first `incoming` of those read,
    /// then those written.
    fn transfer(&mut self, ready: &[bool], incoming: usize) {
        let (from, to) = ready.split_at(incoming);
        let mut finished = Vec::new();
        for k in (0..from.len()).rev().filter(|&k| from[k]) {
            let t = &mut self.incoming[k];
            let mut chunk = [0u8; 65536];
            let n = files::read(t.fd, &mut chunk);
            if n > 0 && t.data.len() + n as usize <= MAX_CLIPBOARD {
                t.data.extend_from_slice(&chunk[..n as usize]);
                continue;
            }
            if n != -EAGAIN {
                let t = self.incoming.remove(k);
                files::close(t.fd);
                // The end of the data (else too long, or an error).
                if n == 0 {
                    finished.push(t);
                } else if t.purpose == Incoming::BRIDGE
                    && let Some(x) = &mut self.x11
                {
                    x.bridge_data(t.token, &[]);
                }
            }
        }
        for k in (0..to.len()).rev().filter(|&k| to[k]) {
            let t = &mut self.outgoing[k];
            let n = files::write(t.fd, &t.data[t.at..]);
            t.at += n.max(0) as usize;
            if t.at == t.data.len() || (n < 0 && n != -EAGAIN) {
                files::close(self.outgoing.remove(k).fd);
            }
        }
        let mut ended = None;
        for t in finished {
            if t.purpose == Incoming::EXPORT {
                drag::export(&t.data);
                continue;
            }
            if t.purpose == Incoming::BRIDGE {
                if let Some(x) = &mut self.x11 {
                    x.bridge_data(t.token, &t.data);
                }
                continue;
            }
            ended = Some(t.client);
            if t.image {
                self.taken.1 = t.data;
            } else {
                self.taken.0 = t.data;
            }
        }
        // Set at once, when the client that copies has sent all its kinds.
        if let Some(client) = ended
            && !self.incoming.iter().any(|o| o.client == client)
        {
            let (text, png) = std::mem::take(&mut self.taken);
            let data = [text.as_slice(), &png].concat();
            if !data.is_empty() && request(CLIPBOARD_SET, &[text.len() as u32], &data).is_some() {
                let kinds = u32::from(!text.is_empty()) * CLIP_TEXT
                    + u32::from(!png.is_empty()) * CLIP_IMAGE;
                self.clipboard = kinds;
                if let Some(x) = &mut self.x11 {
                    x.clipboard_changed(kinds);
                }
                self.offer_to_focused();
            }
        }
    }

    /// Another program of Windows changed the clipboard.
    fn clipboard_changed(&mut self, kinds: u32) {
        self.clipboard = kinds;
        if let Some(x) = &mut self.x11 {
            x.clipboard_changed(kinds);
        }
        // What a client had selected is no longer the clipboard.
        for c in self.clients.iter_mut().flatten() {
            let old = std::mem::take(&mut c.selection);
            if matches!(c.objects.get(&old), Some(Object::DataSource(_))) {
                drop(c.event(old, 2));
            }
        }
        self.offer_to_focused();
    }

    fn offer_to_focused(&mut self) {
        for c in self.clients.iter_mut().flatten() {
            if c.focused() {
                for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                    offer(c, device, self.clipboard);
                }
            }
        }
    }

    /// The surface stops being shown.
    fn unmap(&mut self, i: usize, id: u32) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let root = Self::root_of(c, id);
        let Some(s) = c.surface(id) else {
            return;
        };
        s.copy = Vec::new();
        s.size = (0, 0);
        if let Some(w) = s.window.take() {
            s.focused = false;
            self.close_window(w);
            return;
        }
        if root != id {
            if let Some(p) = c.surface(root) {
                p.children.retain(|&k| k != id);
            }
            if let Some(s) = c.surface(id) {
                s.role = Role::None;
            }
            self.present(i, root, None);
        }
    }

    /// The configure sequence that lets the client attach its first buffer.
    fn configure(&mut self, i: usize, surface: u32, w: u32, h: u32) {
        let serial = self.next_serial();
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let Some(s) = c.surface(surface) else {
            return;
        };
        let Some(xdg) = s.xdg else {
            return;
        };
        let (object, state, focused, popup_size) =
            (s.role_object, s.state, s.focused, s.configured);
        match s.role {
            Role::Toplevel => {
                let mut states = Vec::new();
                if state & MAXIMIZED != 0 {
                    states.push(1);
                }
                if state & FULL != 0 {
                    states.push(2);
                }
                if focused {
                    states.push(4);
                }
                drop(c.event(object, 0).u32(w).u32(h).array(&states));
            }
            Role::Popup { x, y, .. } => {
                let (w, h) = popup_size;
                drop(c.event(object, 0).i32(x).i32(y).u32(w).u32(h));
            }
            _ => return,
        }
        drop(c.event(xdg, 0).u32(serial));
    }

    fn commit(&mut self, i: usize, id: u32) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let root = Self::root_of(c, id);
        let composed = c.surface(root).is_some_and(|s| !s.children.is_empty());
        let Some(s) = c.surface(id) else {
            return;
        };
        let frames = std::mem::take(&mut s.frames);
        let attached = s.attached.take();
        let damage = std::mem::take(&mut s.damage);
        let first = s.xdg.is_some() && s.window.is_none() && attached.is_none();
        self.callbacks.extend(frames.into_iter().map(|f| (i, f)));
        if first {
            self.configure(i, id, 0, 0);
            return;
        }
        match attached {
            None => {}
            Some(None) => self.unmap(i, id),
            Some(Some(buffer)) => {
                let Some(Object::Buffer(b)) = c.objects.get(&buffer) else {
                    return;
                };
                let b = b.clone();
                let Some(s) = c.surface(id) else {
                    return;
                };
                // A cursor, or a surface that may become one: its pixels are kept.
                if matches!(s.role, Role::Cursor | Role::None) && s.xdg.is_none() {
                    if b.width <= MAX_CURSOR && b.height <= MAX_CURSOR {
                        s.size = (b.width, b.height);
                        copy_pixels(&b, &mut s.copy);
                    }
                    drop(c.event(buffer, 0));
                    if c.cursor.is_some_and(|k| k.surface == id) {
                        self.show_cursor(i);
                    }
                    return;
                }
                // The size shown: that of the viewport, else of its part, else of the buffer.
                let part = s.source.map(|p| ((p[2] / 256) as u32, (p[3] / 256) as u32));
                let size = s.destination.or(part).unwrap_or((b.width, b.height));
                let viewed = s.source.is_some() || size != (b.width, b.height);
                let resized = s.size != size;
                s.size = size;
                if viewed {
                    let mut pixels = Vec::new();
                    copy_pixels(&b, &mut pixels);
                    let of = (b.width, b.height);
                    let Some(shown) = scale::viewed(&pixels, of, s.source, size) else {
                        c.protocol_error(id, 2, "viewport outside the buffer");
                        return;
                    };
                    s.copy = shown;
                    self.present(i, root, None);
                } else if composed || id != root {
                    copy_pixels(&b, &mut s.copy);
                    self.present(i, root, None);
                } else {
                    let damage = (!resized).then_some(damage);
                    self.present(i, root, Some((&b, damage)));
                }
                // The content was copied: the client may draw in it again.
                if let Some(c) = self.clients[i].as_mut() {
                    drop(c.event(buffer, 0));
                }
            }
        }
    }

    /// Puts the content of a window's surfaces in its shared buffer, making the window on the
    /// first frame. `direct`: the root's buffer and the changed area, when it is the only one.
    fn present(&mut self, i: usize, root: u32, direct: Option<(&Buffer, Option<Rect>)>) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let parent_window = match c.surface(root) {
            Some(&mut Surface {
                role: Role::Popup { parent, .. },
                ..
            }) => c.surface(parent).and_then(|p| p.window),
            _ => None,
        };
        let parent_origin = match c.surface(root) {
            Some(&mut Surface {
                role: Role::Popup { parent, .. },
                ..
            }) => c
                .surface(parent)
                .and_then(|p| p.geometry)
                .map_or((0, 0), |g| (g.x, g.y)),
            _ => (0, 0),
        };
        let Some(s) = c.surface(root) else {
            return;
        };
        if s.size.0 == 0 || matches!(s.role, Role::None | Role::Subsurface { .. } | Role::Cursor) {
            return;
        }
        let whole = Rect {
            x: 0,
            y: 0,
            w: s.size.0 as i32,
            h: s.size.1 as i32,
        };
        let view = s.geometry.unwrap_or(whole);
        let size = bounded(view.w.max(1), view.h.max(1));
        let window = match s.window {
            Some(w) => w,
            None => {
                let w = self.next_window;
                self.next_window += 1;
                s.window = Some(w);
                w
            }
        };
        let mut new_buffer = false;
        if self.windows.get(&window).map(|w| w.size) != Some(size) {
            let mut flags = 0;
            let (mut parent, mut x, mut y) = (0, 0, 0);
            if size != s.configured {
                flags |= FIT;
            }
            match s.role {
                Role::Popup { x: px, y: py, .. } => {
                    flags |= POPUP | BORDERLESS | FIT;
                    parent = parent_window.unwrap_or(0);
                    (x, y) = (px - parent_origin.0, py - parent_origin.1);
                }
                // A geometry inside the surface is a frame the program draws itself.
                _ if !s.decorated && s.geometry.is_some() => flags |= BORDERLESS,
                _ => {}
            }
            let words = [window, size.0, size.1, flags, parent, x as u32, y as u32];
            let Some(r) = request(BUFFER, &words, s.title.as_bytes()) else {
                return;
            };
            let Some(handle) = r.get(..8).and_then(|b| b.try_into().ok()) else {
                return;
            };
            if s.limits != [0; 4] {
                send_limits(window, s.limits);
            }
            let Some((pixels, view_address)) = map_view(u64::from_le_bytes(handle), size.0, size.1)
            else {
                return;
            };
            let entry = Window {
                client: i,
                surface: root,
                pixels,
                view: view_address,
                size,
            };
            if let Some(old) = self.windows.insert(window, entry) {
                unmap_view(old.view);
            }
            new_buffer = true;
        }
        let w = &self.windows[&window];
        let (width, height) = (size.0 as usize, size.1 as usize);
        // SAFETY: the view has width * height * 4 bytes and only this thread writes it.
        let out = unsafe { std::slice::from_raw_parts_mut(w.pixels, width * height * 4) };
        let damaged = match direct {
            Some((b, damage)) => {
                let d = damage.filter(|_| !new_buffer).unwrap_or(whole);
                let x0 = d.x.saturating_sub(view.x).clamp(0, view.w) as usize;
                let y0 = d.y.saturating_sub(view.y).clamp(0, view.h) as usize;
                let x1 =
                    d.x.saturating_add(d.w)
                        .saturating_sub(view.x)
                        .clamp(0, view.w) as usize;
                let y1 =
                    d.y.saturating_add(d.h)
                        .saturating_sub(view.y)
                        .clamp(0, view.h) as usize;
                let sx = view.x.max(0) as usize;
                let sy = view.y.max(0) as usize;
                let x1 = x1.min((b.width as usize).saturating_sub(sx));
                let y1 = y1.min((b.height as usize).saturating_sub(sy));
                if x1 <= x0 || y1 <= y0 {
                    return;
                }
                for y in y0..y1 {
                    let from = b.offset + (sy + y) * b.stride + (sx + x0) * 4;
                    if let Some(row) = b.map.bytes(from, (x1 - x0) * 4) {
                        let at = (y * width + x0) * 4;
                        out[at..at + row.len()].copy_from_slice(row);
                    }
                }
                [x0, y0, x1 - x0, y1 - y0]
            }
            None => {
                out.fill(0);
                compose(c, root, (-view.x, -view.y), out, (width, height), 0);
                [0, 0, width, height]
            }
        };
        let words = [
            window,
            damaged[0] as u32,
            damaged[1] as u32,
            damaged[2] as u32,
            damaged[3] as u32,
        ];
        request(PRESENT, &words, &[]);
    }

    // ───────────── events of the windows ─────────────

    fn screen_changed(&mut self, w: i32, h: i32) {
        if let Some(x) = &mut self.x11 {
            x.screen_of_windows(w, h);
        }
        let size = (w.max(1) as u32, h.max(1) as u32);
        if self.screen == size {
            return;
        }
        self.screen = size;
        for c in self.clients.iter_mut().flatten() {
            for output in c.of_kind(|o| matches!(o, Object::XdgOutput)) {
                drop(c.event(output, 1).u32(size.0).u32(size.1));
                drop(c.event(output, 2));
            }
            for output in c.of_kind(|o| matches!(o, Object::Output(_))) {
                drop(
                    c.event(output, 1)
                        .u32(3)
                        .u32(size.0)
                        .u32(size.1)
                        .u32(60_000),
                );
                // Version 2 closes a group of changes with `done`.
                if c.of_kind(|o| matches!(o, Object::Output(2..)))
                    .contains(&output)
                {
                    drop(c.event(output, 2));
                }
            }
        }
    }

    fn host_event(&mut self, kind: u32, window: u32, a: i32, b: i32, states: u32) {
        if kind == E_CLIPBOARD {
            self.clipboard_changed(a as u32);
            return;
        }
        // Every window of Windows tells it: all but the first change nothing.
        if kind == E_SCREEN {
            self.screen_changed(a, b);
            return;
        }
        if kind == E_DROP {
            let dropped = drag::take(states);
            if window >= x11::HOST_IDS {
                if let Some(x) = &mut self.x11 {
                    x.drop_at(window, a, b, dropped);
                }
            } else if let Some(w) = self.windows.get(&window) {
                let (i, surface) = (w.client, w.surface);
                let origin = self.clients[i]
                    .as_mut()
                    .and_then(|c| c.surface(surface))
                    .and_then(|s| s.geometry)
                    .map_or((0, 0), |g| (g.x, g.y));
                self.drop_on(i, surface, (a + origin.0, b + origin.1), dropped);
            }
            return;
        }
        if kind == E_RELATIVE {
            self.relative(window, a, b);
            return;
        }
        if kind == E_OUTSIDE {
            self.drag_out();
            return;
        }
        if self.x_drag_event(kind, window, a, b, states) {
            return;
        }
        if self.drag_event(kind, window, a, b) {
            return;
        }
        if window >= x11::HOST_IDS {
            if let Some(x) = &mut self.x11 {
                x.host_event(kind, window, a, b, states);
            }
            return;
        }
        let Some(w) = self.windows.get(&window) else {
            return;
        };
        let (i, surface) = (w.client, w.surface);
        let time = self.now();
        let serial = self.next_serial();
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let origin = c
            .surface(surface)
            .and_then(|s| s.geometry)
            .map_or((0, 0), |g| (g.x, g.y));
        let pointers = c.of_kind(|o| matches!(o, Object::Pointer(_)));
        // Those that know wl_pointer.frame, which closes each group of events.
        let framed = c.of_kind(|o| matches!(o, Object::Pointer(5..)));
        let keyboards = c.of_kind(|o| matches!(o, Object::Keyboard));
        match kind {
            E_CONFIGURE => {
                let size = (a as u32, b as u32);
                if let Some(s) = c.surface(surface) {
                    s.configured = size;
                    s.state = states;
                }
                self.configure(i, surface, size.0, size.1);
            }
            E_CLOSE => {
                if let Some(s) = c.surface(surface) {
                    let object = s.role_object;
                    drop(c.event(object, 1));
                }
            }
            E_ENTER => {
                // The client says which cursor it wants each time the pointer comes in.
                c.pointer_window = window;
                c.cursor = None;
                for p in pointers {
                    drop(
                        c.event(p, 0)
                            .u32(serial)
                            .u32(surface)
                            .fixed(a + origin.0)
                            .fixed(b + origin.1),
                    );
                    if framed.contains(&p) {
                        drop(c.event(p, 5));
                    }
                }
            }
            E_LEAVE => {
                for p in pointers {
                    drop(c.event(p, 1).u32(serial).u32(surface));
                    if framed.contains(&p) {
                        drop(c.event(p, 5));
                    }
                }
            }
            E_MOTION => {
                for p in pointers {
                    drop(
                        c.event(p, 2)
                            .u32(time)
                            .fixed(a + origin.0)
                            .fixed(b + origin.1),
                    );
                    if framed.contains(&p) {
                        drop(c.event(p, 5));
                    }
                }
            }
            E_BUTTON => {
                for p in pointers {
                    // BTN_LEFT, BTN_RIGHT, BTN_MIDDLE...
                    drop(
                        c.event(p, 3)
                            .u32(serial)
                            .u32(time)
                            .u32(a as u32)
                            .u32(b as u32),
                    );
                    if framed.contains(&p) {
                        drop(c.event(p, 5));
                    }
                }
            }
            E_AXIS => {
                for p in pointers {
                    // Already in 24.8: 10 units per wheel notch, as other compositors.
                    drop(c.event(p, 4).u32(time).u32(a as u32).i32(b));
                    if framed.contains(&p) {
                        drop(c.event(p, 5));
                    }
                }
            }
            E_FOCUS => {
                if let Some(s) = c.surface(surface) {
                    s.focused = a != 0;
                }
                if a != 0 {
                    // Before the keyboard enters, as the protocol asks.
                    self.clipboard = states;
                    for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                        offer(c, device, self.clipboard);
                    }
                }
                for k in keyboards {
                    if a != 0 {
                        drop(c.event(k, 1).u32(serial).u32(surface).array(&[]));
                    } else {
                        drop(c.event(k, 2).u32(serial).u32(surface));
                    }
                }
                let size = c.surface(surface).map_or((0, 0), |s| s.configured);
                if c.surface(surface)
                    .is_some_and(|s| matches!(s.role, Role::Toplevel))
                {
                    self.configure(i, surface, size.0, size.1);
                }
            }
            // Repeats (`b` 2) are the program's job.
            E_KEY if b != 2 => {
                for k in keyboards {
                    drop(
                        c.event(k, 3)
                            .u32(serial)
                            .u32(time)
                            .u32(a as u32)
                            .u32(b as u32),
                    );
                }
            }
            E_MODIFIERS => {
                for k in keyboards {
                    drop(
                        c.event(k, 4)
                            .u32(serial)
                            .u32(a as u32)
                            .u32(0)
                            .u32(b as u32)
                            .u32(0),
                    );
                }
            }
            E_POPUP_DONE => {
                if let Some(s) = c.surface(surface) {
                    let object = s.role_object;
                    drop(c.event(object, 1));
                }
            }
            _ => {}
        }
    }
}

/// Tells a data device what the selection is now.
fn offer(c: &mut Client, device: u32, kinds: u32) {
    if kinds == 0 {
        drop(c.event(device, 5).u32(0));
        return;
    }
    let id = c.next_id;
    c.next_id += 1;
    c.objects.insert(id, Object::DataOffer(Offer::Clipboard));
    drop(c.event(device, 0).u32(id));
    let text: &[&str] = if kinds & CLIP_TEXT != 0 {
        &TEXT_TYPES
    } else {
        &[]
    };
    let image = (kinds & CLIP_IMAGE != 0).then_some(&IMAGE_TYPE);
    for t in text.iter().chain(image) {
        drop(c.event(id, 0).string(t));
    }
    drop(c.event(device, 5).u32(id));
}

/// The content of a buffer as premultiplied BGRA rows without padding.
fn copy_pixels(b: &Buffer, out: &mut Vec<u8>) {
    out.clear();
    for y in 0..b.height as usize {
        let row = b.map.bytes(b.offset + y * b.stride, b.width as usize * 4);
        out.extend_from_slice(row.unwrap_or(&[]));
    }
    if !b.alpha {
        out.as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|p| p[3] = 255);
    }
}

/// Draws the surface `id` and its subsurfaces over `out` (premultiplied alpha).
fn compose(
    c: &mut Client,
    id: u32,
    at: (i32, i32),
    out: &mut [u8],
    size: (usize, usize),
    depth: u32,
) {
    if depth > 8 {
        return;
    }
    let Some(s) = c.surface(id) else {
        return;
    };
    let (w, h) = (s.size.0 as usize, s.size.1 as usize);
    if s.copy.len() == w * h * 4 {
        for y in 0..h {
            let ty = at.1 as isize + y as isize;
            if ty < 0 || ty as usize >= size.1 {
                continue;
            }
            for x in 0..w {
                let tx = at.0 as isize + x as isize;
                if tx < 0 || tx as usize >= size.0 {
                    continue;
                }
                let from = &s.copy[(y * w + x) * 4..][..4];
                let to = &mut out[(ty as usize * size.0 + tx as usize) * 4..][..4];
                match from[3] {
                    255 => to.copy_from_slice(from),
                    0 => {}
                    alpha => {
                        let rest = 255 - u32::from(alpha);
                        for k in 0..4 {
                            to[k] = from[k].saturating_add((u32::from(to[k]) * rest / 255) as u8);
                        }
                    }
                }
            }
        }
    }
    for child in s.children.clone() {
        let offset = match c.surface(child) {
            Some(&mut Surface {
                role: Role::Subsurface { x, y, .. },
                ..
            }) => (x, y),
            _ => continue,
        };
        compose(
            c,
            child,
            (at.0.saturating_add(offset.0), at.1.saturating_add(offset.1)),
            out,
            size,
            depth + 1,
        );
    }
}

/// Tells the window server the sizes a window can be given.
pub fn send_limits(window: u32, limits: [u32; 4]) {
    let [a, b, c, d] = limits;
    request(LIMITS, &[window, a, b, c, d], &[]);
}

/// Maps the section of a window: (pixels, view address).
pub(super) fn map_view(handle: u64, w: u32, h: u32) -> Option<(*mut u8, usize)> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile};
    let section = handle as usize as HANDLE;
    let bytes = w as usize * h as usize * 4;
    // SAFETY: a section the broker duplicated into this process; the view outlives the handle.
    let view = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, bytes) };
    // SAFETY: ours to close.
    unsafe { CloseHandle(section) };
    let address = view.Value;
    (!address.is_null()).then_some((address.cast(), address as usize))
}

pub(super) fn unmap_view(address: usize) {
    use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
    // SAFETY: a view made by `map_view` that nothing uses any more.
    unsafe {
        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
            Value: address as *mut _,
        })
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popups_go_where_the_positioner_says() {
        // A menu below a button: anchor bottom-left, growing down and to the right.
        let p = Positioner {
            size: (100, 50),
            anchor_rect: Rect {
                x: 10,
                y: 20,
                w: 40,
                h: 16,
            },
            anchor: 6,
            gravity: 8,
            offset: (0, 2),
        };
        let r = p.place();
        assert_eq!((r.x, r.y, r.w, r.h), (10, 38, 100, 50));
    }

    #[test]
    fn damage_adds_up() {
        let a = Rect {
            x: 0,
            y: 0,
            w: 10,
            h: 10,
        };
        let b = Rect {
            x: 20,
            y: 5,
            w: 5,
            h: 20,
        };
        let u = Rect::default().union(a).union(b);
        assert_eq!((u.x, u.y, u.w, u.h), (0, 0, 25, 25));
    }
}
