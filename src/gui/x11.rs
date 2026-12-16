//! An X11 server, and window manager, for programs that do not speak Wayland. It runs in the
//! compositor's process over the same window server: each window that is a child of the root is
//! a window of Windows. Requests are decoded by `x11rb-protocol`. Every window keeps its own
//! pixels, so nothing has to be redrawn when windows cover each other.

mod desktop;
pub mod dnd;
mod draw;
mod font;
mod glx;
mod input;
mod randr;
mod region;
mod render;
mod requests;
mod selection;
mod shape;
mod wm;
mod xfixes;
mod xinput;
mod xkb;

use super::server::{self, Rect};
use super::*;
use crate::files;
use crate::files::ops::AT_FDCWD;
use crate::sys::network;
use draw::{Gc, Image};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};
use x11rb_protocol::protocol::Request;
use x11rb_protocol::protocol::xproto::{self, Setup};
use x11rb_protocol::x11_utils::{ExtInfoProvider, ExtensionInformation, RequestHeader, Serialize};

const EAGAIN: i64 = 11;
const AF_UNIX: u64 = 1;
const SOCK_STREAM: u64 = 1;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;

pub const ROOT: u32 = 0x26;
const COLORMAP: u32 = 0x20;
const VISUAL: u32 = 0x21;
const VISUAL_ARGB: u32 = 0x22;
/// The server's own window, which holds the text on its way to the clipboard.
const CLIP_WINDOW: u32 = 0x27;
/// Ids of a client's resources: `(index + 1) << ID_SHIFT` and up.
const ID_SHIFT: u32 = 21;
const ID_MASK: u32 = (1 << ID_SHIFT) - 1;
const MAX_CLIENTS: usize = 255;
/// The window server's ids of the windows of X programs start here.
pub const HOST_IDS: u32 = 0x4000_0000;

const BIGREQ: u8 = 128;
const SHM: u8 = 129;
const SHM_EVENT: u8 = 65;
const SHM_ERROR: u8 = 128;
const RENDER: u8 = 130;
const RENDER_ERROR: u8 = 140;
const EXTENSIONS: [(&str, u8, u8, u8); 9] = [
    ("GLX", glx::GLX, glx::GLX_EVENT, glx::GLX_ERROR),
    (
        "RANDR",
        randr::RANDR,
        randr::RANDR_EVENT,
        randr::RANDR_ERROR,
    ),
    (
        "XFIXES",
        xfixes::XFIXES,
        xfixes::XFIXES_EVENT,
        xfixes::XFIXES_ERROR,
    ),
    ("BIG-REQUESTS", BIGREQ, 0, 0),
    ("SHAPE", shape::SHAPE, shape::SHAPE_EVENT, 0),
    ("MIT-SHM", SHM, SHM_EVENT, SHM_ERROR),
    ("RENDER", RENDER, 0, RENDER_ERROR),
    ("XKEYBOARD", xkb::XKB, xkb::XKB_EVENT, xkb::XKB_ERROR),
    (
        "XInputExtension",
        xinput::XINPUT,
        xinput::XINPUT_EVENT,
        xinput::XINPUT_ERROR,
    ),
];

/// Largest request, with BIG-REQUESTS.
const MAX_REQUEST: usize = 64 << 20;
/// A client that does not read its events and replies is dropped past this.
const MAX_QUEUED: usize = 256 << 20;
/// Time between two presents of a window.
const FRAME: Duration = Duration::from_millis(8);

const VALUE: u8 = 2;
const WINDOW: u8 = 3;
const PIXMAP: u8 = 4;
const ATOM: u8 = 5;
const CURSOR_ERROR: u8 = 6;
const FONT_ERROR: u8 = 7;
const MATCH: u8 = 8;
const DRAWABLE: u8 = 9;
const ACCESS: u8 = 10;
const ALLOC: u8 = 11;
const GC: u8 = 13;
const ID_CHOICE: u8 = 14;
const NAME: u8 = 15;
const LENGTH: u8 = 16;
const IMPLEMENTATION: u8 = 17;

/// An X error: its code and the value at fault.
pub struct Error(pub u8, pub u32);
pub type Result<T = ()> = std::result::Result<T, Error>;

struct Extensions;

impl ExtInfoProvider for Extensions {
    fn get_from_major_opcode(&self, major: u8) -> Option<(&str, ExtensionInformation)> {
        let e = EXTENSIONS.iter().find(|e| e.1 == major)?;
        Some((
            e.0,
            ExtensionInformation {
                major_opcode: e.1,
                first_event: e.2,
                first_error: e.3,
            },
        ))
    }

    fn get_from_event_code(&self, _: u8) -> Option<(&str, ExtensionInformation)> {
        None
    }

    fn get_from_error_code(&self, _: u8) -> Option<(&str, ExtensionInformation)> {
        None
    }
}

struct Conn {
    fd: u64,
    input: Vec<u8>,
    out: Vec<u8>,
    /// The connection was set up.
    ready: bool,
    big: bool,
    sequence: u16,
    dead: bool,
}

#[derive(Clone)]
enum Background {
    None,
    Pixel(u32),
    Pixmap(Rc<Image>),
    Parent,
}

struct Property {
    kind: u32,
    format: u8,
    data: Vec<u8>,
}

struct Win {
    parent: u32,
    /// Bottom to top.
    children: Vec<u32>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    border: i32,
    input_only: bool,
    visual: u32,
    /// The content; empty for input-only windows.
    img: Image,
    mapped: bool,
    override_redirect: bool,
    background: Background,
    /// What a resize keeps of the content; 0 (Forget) is the protocol's default.
    bit_gravity: u32,
    border_pixel: u32,
    cursor: u32,
    /// The events each client asked for.
    masks: Vec<(usize, u32)>,
    dont_propagate: u32,
    properties: HashMap<u32, Property>,
    /// Its window of Windows.
    host: Option<u32>,
    /// Where its window of Windows was last asked to be.
    placed: (i32, i32),
    /// Bounding, clip and input regions (none: all of the window), see `shape`.
    shape: [Option<region::Region>; 3],
    /// The clients told when they change.
    shape_watchers: Vec<usize>,
}

impl Win {
    fn new(parent: u32, depth: u8, w: i32, h: i32, input_only: bool) -> Option<Win> {
        let img = if input_only {
            Image::new(0, 0, depth)?
        } else {
            Image::new(w, h, depth)?
        };
        let mut w = Win {
            parent,
            children: Vec::new(),
            x: 0,
            y: 0,
            w,
            h,
            border: 0,
            input_only,
            visual: if depth == 32 { VISUAL_ARGB } else { VISUAL },
            img,
            mapped: false,
            override_redirect: false,
            background: Background::None,
            bit_gravity: 0,
            border_pixel: 0,
            cursor: 0,
            masks: Vec::new(),
            dont_propagate: 0,
            properties: HashMap::new(),
            host: None,
            placed: (0, 0),
            shape: [None, None, None],
            shape_watchers: Vec::new(),
        };
        w.discard();
        Some(w)
    }

    /// Content the protocol leaves undefined (new, or dropped by a resize) is white, so that
    /// what a program without a background draws in black, as xeyes does, can be seen.
    fn discard(&mut self) {
        if !self.input_only && self.visual != VISUAL_ARGB {
            self.img.px.fill(0x00ff_ffff);
        }
    }

    fn mask(&self) -> u32 {
        self.masks.iter().fold(0, |m, c| m | c.1)
    }

    fn rect(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: self.w,
            h: self.h,
        }
    }
}

enum Resource {
    Window(Box<Win>),
    Pixmap(Image),
    Gc(Box<Gc>),
    Font(Rc<font::Font>),
    Cursor(Rc<input::Shape>),
    Colormap,
    Segment(Rc<render::Segment>),
    Picture(Box<render::Picture>),
    GlyphSet(Rc<std::cell::RefCell<render::GlyphSet>>),
    Region(region::Region),
}

/// What is shown of a toplevel window: the section shared with the window server.
struct Shown {
    window: u32,
    pixels: *mut u8,
    view: usize,
    size: (i32, i32),
    /// What the window server was told of the bounding and input regions.
    shape: [Option<region::Region>; 2],
}

pub struct X11 {
    pub listener: u64,
    clients: Vec<Option<Conn>>,
    resources: HashMap<u32, Resource>,
    atoms: Vec<String>,
    atom_ids: HashMap<String, u32>,
    /// By the window server's id.
    shown: HashMap<u32, Shown>,
    next_host: u32,
    /// Changed area of each toplevel window, not yet shown.
    dirty: HashMap<u32, Rect>,
    presented: Instant,
    started: Instant,
    screen: (i32, i32),
    input: input::State,
    selection: selection::State,
    dnd: dnd::State,
    fixes: xfixes::State,
    randr: randr::State,
    glx: glx::State,
    /// A window manager of the container has the screen, see `desktop`.
    desktop: bool,
    fonts: HashMap<(u32, u32), Rc<font::Font>>,
}

impl X11 {
    /// The socket of the display, listening. Made before the program starts, so that it is
    /// there when the program looks for it.
    pub fn listen() -> Option<u64> {
        let _ = files::ops::mkdir(AT_FDCWD, "/tmp/.X11-unix", 0o1777);
        let path = format!("/tmp/.X11-unix/X{X_DISPLAY_NUMBER}");
        let mut address = (AF_UNIX as u16).to_le_bytes().to_vec();
        address.extend_from_slice(path.as_bytes());
        address.push(0);
        // A socket file left by an earlier run of the container.
        let _ = files::ops::remove(AT_FDCWD, &path, false);
        let fd = network::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
        let fd = u64::try_from(fd).ok()?;
        if network::bind(fd, address.as_ptr() as u64, address.len() as u64) != 0
            || network::listen(fd, 32) != 0
        {
            files::close(fd);
            return None;
        }
        Some(fd)
    }

    /// The server over the socket of `listen`. `keysyms`: the four levels of each evdev code.
    pub fn new(listener: u64, screen: (u32, u32), keysyms: Vec<u32>) -> X11 {
        let screen = (screen.0.min(32767) as i32, screen.1.min(32767) as i32);
        let mut x = X11 {
            listener,
            clients: Vec::new(),
            resources: HashMap::new(),
            atoms: Vec::new(),
            atom_ids: HashMap::new(),
            shown: HashMap::new(),
            next_host: HOST_IDS,
            dirty: HashMap::new(),
            presented: Instant::now(),
            started: Instant::now(),
            screen,
            input: input::State::new(keysyms),
            selection: selection::State::default(),
            dnd: dnd::State::default(),
            fixes: xfixes::State::default(),
            randr: randr::State::new(screen),
            glx: glx::State::default(),
            desktop: false,
            fonts: HashMap::new(),
        };
        x.create_root();
        // As on Xorg, the pointer starts at the centre: at the corner it would be over a
        // panel's button until the first move of the mouse.
        x.input.root = (screen.0 / 2, screen.1 / 2);
        x
    }

    fn create_root(&mut self) {
        for name in selection::PREDEFINED {
            self.intern(name);
        }
        let (w, h) = self.screen;
        // The root has no pixels: nothing drawn on it is shown.
        let Some(mut root) = Win::new(0, 24, w, h, true) else {
            return;
        };
        root.input_only = false;
        root.mapped = true;
        self.resources
            .insert(ROOT, Resource::Window(Box::new(root)));
        if let Some(mut clip) = Win::new(ROOT, 24, 1, 1, true) {
            clip.x = -10;
            clip.y = -10;
            self.resources
                .insert(CLIP_WINDOW, Resource::Window(Box::new(clip)));
        }
        self.resources.insert(COLORMAP, Resource::Colormap);
        self.describe_window_manager();
    }

    /// The properties of the root by which programs know the window manager.
    fn describe_window_manager(&mut self) {
        let window = self.intern("WINDOW");
        let atom = self.intern("ATOM");
        let check = self.intern("_NET_SUPPORTING_WM_CHECK");
        let supported: Vec<u8> = [
            "_NET_SUPPORTING_WM_CHECK",
            "_NET_WM_NAME",
            "_NET_WM_STATE",
            "_NET_WM_STATE_FULLSCREEN",
            "_NET_WM_STATE_MAXIMIZED_VERT",
            "_NET_WM_STATE_MAXIMIZED_HORZ",
            "_NET_WM_MOVERESIZE",
        ]
        .iter()
        .flat_map(|n| self.intern(n).to_le_bytes())
        .collect();
        let net_supported = self.intern("_NET_SUPPORTED");
        let name = self.intern("_NET_WM_NAME");
        let utf8 = self.intern("UTF8_STRING");
        let property = |kind, format, data: Vec<u8>| Property { kind, format, data };
        if let Some(root) = self.window_mut(ROOT) {
            root.properties.insert(
                check,
                property(window, 32, CLIP_WINDOW.to_le_bytes().to_vec()),
            );
            root.properties
                .insert(net_supported, property(atom, 32, supported));
        }
        if let Some(own) = self.window_mut(CLIP_WINDOW) {
            own.properties.insert(
                check,
                property(window, 32, CLIP_WINDOW.to_le_bytes().to_vec()),
            );
            own.properties
                .insert(name, property(utf8, 8, b"Elfo".to_vec()));
        }
    }

    /// Takes back what `describe_window_manager` says: a window manager came to say it.
    fn forget_window_manager(&mut self) {
        for name in ["_NET_SUPPORTING_WM_CHECK", "_NET_SUPPORTED"] {
            let atom = self.intern(name);
            let removed = self
                .window_mut(ROOT)
                .is_some_and(|w| w.properties.remove(&atom).is_some());
            if removed {
                self.property_notify(ROOT, atom, true);
            }
        }
    }

    // ───────────── connections ─────────────

    /// The descriptors to poll, with whether there is something to write to each.
    pub fn descriptors(&self) -> impl Iterator<Item = (usize, u64, bool)> + '_ {
        self.clients
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.as_ref().map(|c| (i, c.fd, !c.out.is_empty())))
    }

    pub fn accept(&mut self) {
        let fd = network::accept(self.listener, 0, 0, SOCK_NONBLOCK | SOCK_CLOEXEC);
        let Ok(fd) = u64::try_from(fd) else {
            return;
        };
        let conn = Conn {
            fd,
            input: Vec::new(),
            out: Vec::new(),
            ready: false,
            big: false,
            sequence: 0,
            dead: false,
        };
        match self.clients.iter().position(Option::is_none) {
            Some(i) => self.clients[i] = Some(conn),
            None if self.clients.len() < MAX_CLIENTS => self.clients.push(Some(conn)),
            None => {
                files::close(fd);
            }
        }
    }

    pub fn read(&mut self, i: usize) {
        // What is there now: programs send many requests at once.
        for _ in 0..16 {
            let Some(c) = self.clients[i].as_mut() else {
                return;
            };
            let at = c.input.len();
            c.input.resize(at + 65536, 0);
            let iov = [c.input[at..].as_mut_ptr() as u64, 65536];
            let mut msg = [0u64, 0, iov.as_ptr() as u64, 1, 0, 0, 0];
            let n = network::recvmsg(c.fd, msg.as_mut_ptr() as u64, MSG_DONTWAIT);
            c.input.truncate(at + n.max(0) as usize);
            if n == -EAGAIN {
                break;
            }
            if n <= 0 {
                c.dead = true;
                break;
            }
            if n < 65536 {
                break;
            }
        }
        self.process(i);
    }

    /// Handles the whole requests received from a client.
    fn process(&mut self, i: usize) {
        let mut input = match self.clients[i].as_mut() {
            Some(c) => std::mem::take(&mut c.input),
            None => return,
        };
        let mut at = 0;
        loop {
            let Some(c) = self.clients[i].as_mut() else {
                return;
            };
            let rest = &input[at..];
            if !c.ready {
                match self.setup(i, rest) {
                    0 => break,
                    n => {
                        at += n;
                        continue;
                    }
                }
            }
            if rest.len() < 4 {
                break;
            }
            let short = usize::from(u16::from_le_bytes([rest[2], rest[3]]));
            let (header, length) = if short == 0 && c.big {
                if rest.len() < 8 {
                    break;
                }
                let long = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
                (8, long as usize * 4)
            } else {
                (4, short * 4)
            };
            if length < header || length > MAX_REQUEST {
                c.dead = true;
                break;
            }
            if rest.len() < length {
                break;
            }
            c.sequence = c.sequence.wrapping_add(1);
            let (major, minor) = (rest[0], rest[1]);
            let head = RequestHeader {
                major_opcode: major,
                minor_opcode: minor,
                remaining_length: ((length - header) / 4) as u32,
            };
            let body = &rest[header..length];
            // The keyboard and input extensions read their own requests.
            let outcome = match major {
                xkb::XKB => self.xkb(i, minor, body),
                xinput::XINPUT => self.xinput(i, minor, body),
                glx::GLX => self.glx(i, minor, body),
                _ => match Request::parse(head, body, &mut Vec::new(), &Extensions) {
                    Ok(request) => self.request(i, request),
                    Err(_) => Err(Error(LENGTH, 0)),
                },
            };
            if let Err(Error(code, value)) = outcome {
                let minor = if major >= 128 { u16::from(minor) } else { 0 };
                self.error(i, code, value, major, minor);
            }
            at += length;
            if self.clients[i].as_ref().is_none_or(|c| c.dead) {
                break;
            }
        }
        if let Some(c) = self.clients[i].as_mut() {
            input.drain(..at);
            c.input = input;
        }
    }

    /// The connection setup. Returns the bytes used, 0 if it is not all there.
    fn setup(&mut self, i: usize, data: &[u8]) -> usize {
        if data.len() < 12 {
            return 0;
        }
        let word = |at: usize| usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
        let length = 12 + word(6).next_multiple_of(4) + word(8).next_multiple_of(4);
        // Only little-endian programs run here.
        if data[0] != b'l' {
            if let Some(c) = self.clients[i].as_mut() {
                c.dead = true;
            }
            return data.len();
        }
        if data.len() < length {
            return 0;
        }
        let (w, h) = self.screen;
        let visual = |visual_id| xproto::Visualtype {
            visual_id,
            class: xproto::VisualClass::TRUE_COLOR,
            bits_per_rgb_value: 8,
            colormap_entries: 256,
            red_mask: 0xff0000,
            green_mask: 0xff00,
            blue_mask: 0xff,
        };
        let format = |depth, bits_per_pixel| xproto::Format {
            depth,
            bits_per_pixel,
            scanline_pad: 32,
        };
        let setup = Setup {
            status: 1,
            protocol_major_version: 11,
            protocol_minor_version: 0,
            length: 0,
            release_number: 12_101_000,
            resource_id_base: (i as u32 + 1) << ID_SHIFT,
            resource_id_mask: ID_MASK,
            motion_buffer_size: 0,
            maximum_request_length: u16::MAX,
            image_byte_order: xproto::ImageOrder::LSB_FIRST,
            bitmap_format_bit_order: xproto::ImageOrder::LSB_FIRST,
            bitmap_format_scanline_unit: 32,
            bitmap_format_scanline_pad: 32,
            min_keycode: 8,
            max_keycode: 255,
            vendor: b"Elfo".to_vec(),
            pixmap_formats: [
                (1, 1),
                (4, 8),
                (8, 8),
                (15, 16),
                (16, 16),
                (24, 32),
                (32, 32),
            ]
            .map(|(depth, bits)| format(depth, bits))
            .to_vec(),
            roots: vec![xproto::Screen {
                root: ROOT,
                default_colormap: COLORMAP,
                white_pixel: 0xffffff,
                black_pixel: 0,
                current_input_masks: 0u32.into(),
                width_in_pixels: w as u16,
                height_in_pixels: h as u16,
                width_in_millimeters: millimeters(w),
                height_in_millimeters: millimeters(h),
                min_installed_maps: 1,
                max_installed_maps: 1,
                root_visual: VISUAL,
                backing_stores: xproto::BackingStore::NOT_USEFUL,
                save_unders: false,
                root_depth: 24,
                allowed_depths: vec![
                    xproto::Depth {
                        depth: 24,
                        visuals: vec![visual(VISUAL)],
                    },
                    xproto::Depth {
                        depth: 32,
                        visuals: vec![visual(VISUAL_ARGB)],
                    },
                    xproto::Depth {
                        depth: 1,
                        visuals: Vec::new(),
                    },
                    xproto::Depth {
                        depth: 8,
                        visuals: Vec::new(),
                    },
                    xproto::Depth {
                        depth: 4,
                        visuals: Vec::new(),
                    },
                    xproto::Depth {
                        depth: 15,
                        visuals: Vec::new(),
                    },
                    xproto::Depth {
                        depth: 16,
                        visuals: Vec::new(),
                    },
                ],
            }],
        };
        let mut reply = setup.serialize();
        let units = ((reply.len() - 8) / 4) as u16;
        reply[6..8].copy_from_slice(&units.to_le_bytes());
        if let Some(c) = self.clients[i].as_mut() {
            c.out.extend_from_slice(&reply);
            c.ready = true;
        }
        length
    }

    /// Sends a reply: its sequence number and length are filled in here.
    fn reply<R>(&mut self, i: usize, reply: &R)
    where
        R: Serialize,
        R::Bytes: AsRef<[u8]>,
    {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let bytes = reply.serialize();
        let start = c.out.len();
        c.out.extend_from_slice(bytes.as_ref());
        let length = (c.out.len() - start).max(32).next_multiple_of(4);
        c.out.resize(start + length, 0);
        c.out[start + 2..start + 4].copy_from_slice(&c.sequence.to_le_bytes());
        let units = ((length - 32) / 4) as u32;
        c.out[start + 4..start + 8].copy_from_slice(&units.to_le_bytes());
    }

    /// Sends a reply written by hand: its second byte, and what follows the length.
    fn reply_bytes(&mut self, i: usize, data: u8, body: &[u8]) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let start = c.out.len();
        c.out.extend_from_slice(&[1, data, 0, 0, 0, 0, 0, 0]);
        c.out.extend_from_slice(body);
        let length = (c.out.len() - start).max(32).next_multiple_of(4);
        c.out.resize(start + length, 0);
        c.out[start + 2..start + 4].copy_from_slice(&c.sequence.to_le_bytes());
        let units = ((length - 32) / 4) as u32;
        c.out[start + 4..start + 8].copy_from_slice(&units.to_le_bytes());
    }

    /// Queues an event of any length for a client, with its sequence number.
    fn long_event(&mut self, i: usize, event: &[u8]) {
        if let Some(c) = self.clients.get_mut(i).and_then(Option::as_mut) {
            let start = c.out.len();
            c.out.extend_from_slice(event);
            c.out[start + 2..start + 4].copy_from_slice(&c.sequence.to_le_bytes());
        }
    }

    fn error(&mut self, i: usize, code: u8, value: u32, major: u8, minor: u16) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        if std::env::var_os("ELFO_GUI_TRACE").is_some() {
            eprintln!("elfo: gui: X error {code} (value {value:#x}) for request {major}.{minor}");
        }
        let mut e = [0u8; 32];
        e[1] = code;
        e[2..4].copy_from_slice(&c.sequence.to_le_bytes());
        e[4..8].copy_from_slice(&value.to_le_bytes());
        e[8..10].copy_from_slice(&minor.to_le_bytes());
        e[10] = major;
        c.out.extend_from_slice(&e);
    }

    /// Queues an event for a client, with its sequence number.
    fn event(&mut self, i: usize, mut event: [u8; 32]) {
        if let Some(c) = self.clients.get_mut(i).and_then(Option::as_mut) {
            event[2..4].copy_from_slice(&c.sequence.to_le_bytes());
            c.out.extend_from_slice(&event);
        }
    }

    /// Sends an event to whoever asked for one of the events of `mask` on a window.
    fn deliver(&mut self, window: u32, mask: u32, event: [u8; 32]) {
        let Some(w) = self.window(window) else {
            return;
        };
        let to: Vec<usize> = w
            .masks
            .iter()
            .filter(|c| c.1 & mask != 0)
            .map(|c| c.0)
            .collect();
        for i in to {
            self.event(i, event);
        }
    }

    pub fn flush(&mut self) {
        for i in 0..self.clients.len() {
            let Some(c) = self.clients[i].as_mut() else {
                continue;
            };
            let mut sent = 0;
            while sent < c.out.len() {
                let rest = &c.out[sent..];
                let iov = [rest.as_ptr() as u64, rest.len() as u64];
                let msg = [0u64, 0, iov.as_ptr() as u64, 1, 0, 0, 0];
                let n = network::sendmsg(c.fd, msg.as_ptr() as u64, MSG_DONTWAIT | MSG_NOSIGNAL);
                if n == -EAGAIN {
                    break;
                }
                if n <= 0 {
                    c.dead = true;
                    break;
                }
                sent += n as usize;
            }
            c.out.drain(..sent);
            if c.out.is_empty() {
                c.out.shrink_to(1 << 16);
            }
            if c.dead || c.out.len() > MAX_QUEUED {
                self.disconnect(i);
            }
        }
    }

    /// Frees all that a client made.
    fn disconnect(&mut self, i: usize) {
        let Some(c) = self.clients[i].take() else {
            return;
        };
        files::close(c.fd);
        self.save_windows(i);
        let mine = |id: u32| (id >> ID_SHIFT) as usize == i + 1;
        let windows: Vec<u32> = self
            .resources
            .iter()
            .filter(|(id, r)| mine(**id) && matches!(r, Resource::Window(_)))
            .map(|(&id, _)| id)
            .collect();
        for id in windows {
            self.destroy(id);
        }
        self.resources.retain(|&id, _| !mine(id));
        for r in self.resources.values_mut() {
            if let Resource::Window(w) = r {
                w.masks.retain(|m| m.0 != i);
                w.shape_watchers.retain(|&c| c != i);
            }
        }
        self.forget_client_input(i);
        self.forget_client_selections(i);
        self.fixes.forget_client(i, mine);
        self.randr.forget_client(i);
        self.check_window_manager();
    }

    fn client_of(&self, id: u32) -> Option<usize> {
        let i = (id >> ID_SHIFT).checked_sub(1)? as usize;
        self.clients.get(i)?.as_ref().map(|_| i)
    }

    fn now(&self) -> u32 {
        (self.started.elapsed().as_millis() as u32).max(1)
    }

    // ───────────── resources ─────────────

    fn window(&self, id: u32) -> Option<&Win> {
        match self.resources.get(&id) {
            Some(Resource::Window(w)) => Some(w),
            _ => None,
        }
    }

    fn window_mut(&mut self, id: u32) -> Option<&mut Win> {
        match self.resources.get_mut(&id) {
            Some(Resource::Window(w)) => Some(w),
            _ => None,
        }
    }

    fn need_window(&self, id: u32) -> Result<&Win> {
        self.window(id).ok_or(Error(WINDOW, id))
    }

    fn image(&self, drawable: u32) -> Result<&Image> {
        match self.resources.get(&drawable) {
            Some(Resource::Window(w)) => Ok(&w.img),
            Some(Resource::Pixmap(p)) => Ok(p),
            _ => Err(Error(DRAWABLE, drawable)),
        }
    }

    /// What an area of a drawable shows: a window with the windows inside it, as
    /// screenshots expect.
    fn snapshot(&self, drawable: u32, area: Rect) -> Result<Image> {
        let mut piece = self.image(drawable)?.crop(area).ok_or(Error(ALLOC, 0))?;
        // The screen only has an image of its own on a desktop.
        if self
            .window(drawable)
            .is_some_and(|w| !w.children.is_empty() && (drawable != ROOT || self.desktop))
        {
            let all = Rect {
                x: 0,
                y: 0,
                w: area.w,
                h: area.h,
            };
            let width = area.w as usize;
            self.compose(drawable, (-area.x, -area.y), all, &mut piece.px, width, 0);
        }
        Ok(piece)
    }

    fn image_mut(&mut self, drawable: u32) -> Result<&mut Image> {
        match self.resources.get_mut(&drawable) {
            Some(Resource::Window(w)) => Ok(&mut w.img),
            Some(Resource::Pixmap(p)) => Ok(p),
            _ => Err(Error(DRAWABLE, drawable)),
        }
    }

    fn gc(&self, id: u32) -> Result<&Gc> {
        match self.resources.get(&id) {
            Some(Resource::Gc(g)) => Ok(g),
            _ => Err(Error(GC, id)),
        }
    }

    /// An id a client may give to a new resource.
    fn free_id(&self, i: usize, id: u32) -> Result {
        if (id >> ID_SHIFT) as usize != i + 1 || self.resources.contains_key(&id) {
            return Err(Error(ID_CHOICE, id));
        }
        Ok(())
    }

    // ───────────── showing ─────────────

    /// The child of the root a window is in, and where the window is inside it.
    fn toplevel(&self, mut id: u32) -> Option<(u32, i32, i32)> {
        let (mut x, mut y) = (0, 0);
        for _ in 0..64 {
            let w = self.window(id)?;
            if !w.mapped {
                return None;
            }
            if w.parent == ROOT {
                return Some((id, x, y));
            }
            x += w.x + w.border;
            y += w.y + w.border;
            id = w.parent;
        }
        None
    }

    /// Marks an area of a window as changed.
    fn damage(&mut self, window: u32, area: Rect) {
        let Some(w) = self.window(window) else {
            return;
        };
        let area = area.intersect(w.rect());
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        // On a desktop the screen is the one window shown.
        let shown = if !self.desktop {
            self.toplevel(window)
        } else if window == ROOT {
            Some((ROOT, 0, 0))
        } else {
            self.toplevel(window).and_then(|(top, x, y)| {
                let t = self.window(top)?;
                Some((ROOT, x + t.x + t.border, y + t.y + t.border))
            })
        };
        if let Some((top, x, y)) = shown {
            let area = Rect {
                x: area.x + x,
                y: area.y + y,
                ..area
            };
            let dirty = self.dirty.entry(top).or_default();
            *dirty = dirty.union(area);
        }
    }

    fn damage_all(&mut self, window: u32) {
        if let Some(r) = self.window(window).map(Win::rect) {
            self.damage(window, r);
        }
    }

    /// Time until the windows changed must be shown.
    pub fn due(&self) -> Option<Duration> {
        (!self.dirty.is_empty()).then(|| FRAME.saturating_sub(self.presented.elapsed()))
    }

    /// Shows what changed, at most once a frame.
    pub fn present(&mut self) {
        if self.dirty.is_empty() || self.presented.elapsed() < FRAME {
            return;
        }
        self.present_now();
    }

    /// Shows what changed without waiting for the next frame: what the host is asked next needs
    /// the windows to be there.
    fn present_now(&mut self) {
        self.presented = Instant::now();
        for (window, area) in std::mem::take(&mut self.dirty) {
            self.present_window(window, area);
        }
    }

    fn present_window(&mut self, window: u32, area: Rect) {
        let Some(w) = self.window(window) else {
            return;
        };
        let screen = window == ROOT;
        if !w.mapped || w.input_only || screen != self.desktop || !(screen || w.parent == ROOT) {
            return;
        }
        let size = (w.w.max(1), w.h.max(1));
        let (at, override_redirect) = ((w.x + w.border, w.y + w.border), w.override_redirect);
        let host = match w.host {
            Some(h) => h,
            None => {
                self.next_host += 1;
                self.next_host
            }
        };
        let mut area = area;
        if self.shown.get(&host).map(|s| s.size) != Some(size) {
            let flags = if screen {
                BORDERLESS | FIT | SCREEN | DESKTOP
            } else if override_redirect {
                POPUP | BORDERLESS | FIT | SCREEN
            } else if self.undecorated(window) {
                BORDERLESS | FIT
            } else {
                FIT
            };
            let words = [
                host,
                size.0 as u32,
                size.1 as u32,
                flags,
                0,
                at.0 as u32,
                at.1 as u32,
            ];
            let title = if screen {
                "Elfo".to_string()
            } else {
                self.title(window)
            };
            let Some(r) = server::request(BUFFER, &words, title.as_bytes()) else {
                return;
            };
            let Some(handle) = r.get(..8).and_then(|b| b.try_into().ok()) else {
                return;
            };
            let Some((pixels, view)) =
                server::map_view(u64::from_le_bytes(handle), size.0 as u32, size.1 as u32)
            else {
                return;
            };
            let mut shown = Shown {
                window,
                pixels,
                view,
                size,
                shape: [None, None],
            };
            if let Some(old) = self.shown.remove(&host) {
                server::unmap_view(old.view);
                shown.shape = old.shape;
            }
            self.shown.insert(host, shown);
            if let Some(w) = self.window_mut(window) {
                w.host = Some(host);
                w.placed = at;
            }
            self.tell_limits(window);
            area = Rect {
                x: 0,
                y: 0,
                w: size.0,
                h: size.1,
            };
        }
        self.tell_shape(window, host);
        let area = area.intersect(Rect {
            x: 0,
            y: 0,
            w: size.0,
            h: size.1,
        });
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        let Some(shown) = self.shown.get(&host) else {
            return;
        };
        // SAFETY: the view has width * height pixels and only this thread writes it.
        let out = unsafe {
            std::slice::from_raw_parts_mut(
                shown.pixels.cast::<u32>(),
                size.0 as usize * size.1 as usize,
            )
        };
        self.compose(window, (0, 0), area, out, size.0 as usize, 0);
        let words = [
            host,
            area.x as u32,
            area.y as u32,
            area.w as u32,
            area.h as u32,
        ];
        server::request(PRESENT, &words, &[]);
    }

    /// Tells the window server the shape of a window, when it changed.
    fn tell_shape(&mut self, window: u32, host: u32) {
        for (slot, kind) in [shape::BOUNDING, shape::INPUT].into_iter().enumerate() {
            let Some(w) = self.window(window) else {
                return;
            };
            let now = &w.shape[kind];
            if self.shown.get(&host).is_none_or(|s| s.shape[slot] == *now) {
                continue;
            }
            let now = now.clone();
            let mut data = Vec::new();
            for r in now.iter().flat_map(|r| r.rects()).take(MAX_SHAPE) {
                for v in [r.x, r.y, r.x.saturating_add(r.w), r.y.saturating_add(r.h)] {
                    data.extend_from_slice(&v.to_le_bytes());
                }
            }
            server::request(SHAPE, &[host, slot as u32, u32::from(now.is_some())], &data);
            if let Some(s) = self.shown.get_mut(&host) {
                s.shape[slot] = now;
            }
        }
    }

    /// Draws a window and its children over `out`, inside `clip` (both in toplevel
    /// coordinates).
    fn compose(
        &self,
        id: u32,
        at: (i32, i32),
        clip: Rect,
        out: &mut [u32],
        width: usize,
        depth: u32,
    ) {
        let Some(w) = self.window(id) else {
            return;
        };
        let inside = clip.intersect(Rect {
            x: at.0,
            y: at.1,
            w: w.w,
            h: w.h,
        });
        if inside.w <= 0 || inside.h <= 0 {
            return;
        }
        // A shaped window and its children show only inside its shape.
        match w.visible() {
            Some(visible) => {
                for &r in visible.offset(at.0, at.1).rects() {
                    let part = inside.intersect(r);
                    if part.w > 0 && part.h > 0 {
                        self.compose_part(w, at, part, out, width, depth);
                    }
                }
            }
            None => self.compose_part(w, at, inside, out, width, depth),
        }
    }

    /// Draws the part of a window that is inside `inside`.
    fn compose_part(
        &self,
        w: &Win,
        at: (i32, i32),
        inside: Rect,
        out: &mut [u32],
        width: usize,
        depth: u32,
    ) {
        if !w.input_only {
            let translucent = depth > 0 && w.img.depth == 32;
            for y in inside.y..inside.y + inside.h {
                let from = &w.img.row(y - at.1)[(inside.x - at.0) as usize..][..inside.w as usize];
                let to = &mut out[y as usize * width + inside.x as usize..][..inside.w as usize];
                if translucent {
                    for (to, &from) in to.iter_mut().zip(from) {
                        *to = render::over(from, *to);
                    }
                } else {
                    to.copy_from_slice(from);
                }
            }
        }
        if depth > 32 {
            return;
        }
        for &child in &w.children {
            let Some(c) = self.window(child) else {
                continue;
            };
            if !c.mapped || c.input_only {
                continue;
            }
            let outer = Rect {
                x: at.0 + c.x,
                y: at.1 + c.y,
                w: c.w + 2 * c.border,
                h: c.h + 2 * c.border,
            };
            let inner = (outer.x + c.border, outer.y + c.border);
            if c.border > 0 {
                let edge = outer.intersect(inside);
                for y in edge.y..edge.y + edge.h {
                    for x in edge.x..edge.x + edge.w {
                        if (x < inner.0 || y < inner.1 || x >= inner.0 + c.w || y >= inner.1 + c.h)
                            && c.shape[shape::BOUNDING]
                                .as_ref()
                                .is_none_or(|r| r.contains(x - inner.0, y - inner.1))
                        {
                            out[y as usize * width + x as usize] = c.border_pixel;
                        }
                    }
                }
            }
            self.compose(child, inner, inside, out, width, depth + 1);
        }
    }

    /// Takes a toplevel window out of the screen.
    fn hide(&mut self, window: u32) {
        let Some(host) = self.window_mut(window).and_then(|w| w.host.take()) else {
            return;
        };
        self.dirty.remove(&window);
        if let Some(s) = self.shown.remove(&host) {
            server::request(DESTROY, &[host], &[]);
            server::unmap_view(s.view);
        }
        self.host_window_gone(host);
    }

    /// The window of the program shown in a window of Windows.
    fn hosted(&self, host: u32) -> Option<u32> {
        self.shown.get(&host).map(|s| s.window)
    }
}

/// The size of so many pixels at 96 to the inch.
fn millimeters(pixels: i32) -> u16 {
    (pixels * 254 / 960) as u16
}
