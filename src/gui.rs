//! Native windows for Linux graphical programs (`--gui`), without VNC or a virtual machine.
//!
//! The guest talks Wayland to a compositor that runs inside the container, in a hidden process
//! of the tree (`server`): it reads the clients' shared memory and copies each frame into a
//! section it shares with the window server (`host`), which runs outside the AppContainer in
//! the parent process and shows one Win32 window per Wayland window. Input goes back through a
//! pipe. The guest's bytes are only parsed inside the sandbox. The same process is the X server
//! (`x11`) of the programs that do not speak Wayland.

mod drag;
pub mod host;
mod keymap;
mod server;
mod wire;
mod x11;

/// Request to the window server (first byte).
pub const OPEN: u8 = 0;
/// A new shared buffer for a window, creating the window if needed.
pub const BUFFER: u8 = 1;
pub const PRESENT: u8 = 2;
pub const TITLE: u8 = 3;
pub const DESTROY: u8 = 4;
pub const ACTION: u8 = 5;
/// Data to the clipboard of Windows (the length of the text, then the text and the PNG image),
/// and from it (0 for the text, 1 for the image). Only served while a window of the container
/// has the focus.
pub const CLIPBOARD_SET: u8 = 6;
pub const CLIPBOARD_GET: u8 = 7;
/// A part of what was dropped: the drop, the item and the chunk of it.
pub const DROP_GET: u8 = 14;
/// A drag between programs starts (1) or ends (0): the pointer is reported over every window of
/// the container, although the button holds it for one.
pub const DRAG: u8 = 15;
/// A part of what is dragged out: kind (`DROP_*`), whether it begins the item, the length of the
/// name, the name and the data.
pub const DRAG_FILE: u8 = 16;
/// Hands what was staged to a drag of Windows.
pub const DRAG_OUT: u8 = 17;
/// How the program holds the mouse of a window: window, then a `LOCK_*`.
pub const POINTER_LOCK: u8 = 18;
pub const LOCK_FREE: u32 = 0;
/// The pointer stays inside the window.
pub const LOCK_INSIDE: u32 = 1;
/// The pointer stays still: only the movement of the mouse is told.
pub const LOCK_STILL: u32 = 2;
/// The pointer is free, and the movement of the mouse is told too.
pub const LOCK_WATCH: u32 = 3;
/// Kinds of the items of a drop.
pub const DROP_TEXT: u32 = 1;
pub const DROP_DIR: u32 = 2;
pub const DROP_FILE: u32 = 3;
pub const DROP_CHUNK: usize = 1 << 22;
/// The mouse cursor over a window: window, width, height, hot spot, then the pixels.
pub const CURSOR: u8 = 8;
/// Moves a window: window, then the screen position of its content.
pub const PLACE: u8 = 9;
/// The glyphs of a fixed font: height, width (0: the font's own), style (1 bold, 2 italic).
pub const FONT: u8 = 10;
/// The sizes a window can be given: window, smallest width and height, largest (0: none).
pub const LIMITS: u8 = 11;
/// The shape of a window: window, 0 for what exists and 1 for what takes the pointer, 1 if
/// shaped, then left, top, right and bottom of each rectangle.
pub const SHAPE: u8 = 12;
/// Moves the pointer to a place of the screen, while a window of the container has the focus.
pub const WARP: u8 = 13;
/// Most rectangles of a shape.
pub const MAX_SHAPE: usize = 1 << 14;

/// Largest text that goes through the clipboard.
pub const MAX_CLIPBOARD: usize = 64 << 20;
/// What the clipboard of Windows holds.
pub const CLIP_TEXT: u32 = 1;
pub const CLIP_IMAGE: u32 = 2;
/// Largest cursor, on each side.
pub const MAX_CURSOR: u32 = 256;

/// `BUFFER` flags: the client chose this size (the window follows it).
pub const FIT: u32 = 1;
/// The program draws its own frame: a window without the Windows one.
pub const BORDERLESS: u32 = 2;
/// A menu or tooltip over its parent.
pub const POPUP: u32 = 4;
/// The position given is on the screen, not inside the parent.
pub const SCREEN: u32 = 8;
/// The whole screen of an X server with a window manager of its own: keys that close windows
/// go to it, and closing the window of Windows ends the session.
pub const DESKTOP: u32 = 16;

/// `ACTION` codes.
pub const MOVE: u32 = 1;
pub const MINIMIZE: u32 = 2;
pub const MAXIMIZE: u32 = 3;
pub const RESTORE: u32 = 4;
pub const FULLSCREEN: u32 = 5;
/// `RESIZE + edges` (xdg_toplevel edges 1..10).
pub const RESIZE: u32 = 16;

/// Events from the window server: records of six little-endian `u32`.
pub const EVENT_SIZE: usize = 24;
pub const E_CONFIGURE: u32 = 1;
pub const E_CLOSE: u32 = 2;
pub const E_ENTER: u32 = 3;
pub const E_LEAVE: u32 = 4;
pub const E_MOTION: u32 = 5;
pub const E_BUTTON: u32 = 6;
pub const E_AXIS: u32 = 7;
pub const E_FOCUS: u32 = 8;
pub const E_KEY: u32 = 9;
pub const E_MODIFIERS: u32 = 10;
pub const E_POPUP_DONE: u32 = 11;
/// Another program of Windows changed the clipboard: `a` is 1 if it has text.
pub const E_CLIPBOARD: u32 = 12;
/// A window moved: `a`, `b` are where its content is on the screen.
pub const E_MOVE: u32 = 13;
/// The monitor of Windows has another resolution: `a`, `b` are its size.
pub const E_SCREEN: u32 = 14;
/// Files or text were dropped: `a`, `b` are the place in the window, `c` the drop.
pub const E_DROP: u32 = 15;
/// The pointer of a drag between programs left every window of the container.
pub const E_OUTSIDE: u32 = 16;
/// The mouse of a held window moved by `a`, `b`, wherever the pointer is.
pub const E_RELATIVE: u32 = 17;

/// The window server's ids of the windows of X programs start here.
pub const X_HOST_IDS: u32 = x11::HOST_IDS;

/// State bits of `E_CONFIGURE`.
pub const MAXIMIZED: u32 = 1;
pub const FULL: u32 = 2;

/// Directory of the Wayland socket (`XDG_RUNTIME_DIR`) and its name (`WAYLAND_DISPLAY`).
pub const RUNTIME_DIR: &str = "/tmp/.elfo-gui";
pub const DISPLAY: &str = "wayland-0";
/// The X display (`DISPLAY=:0`).
pub const X_DISPLAY_NUMBER: u32 = 0;

/// Starts the compositor of this container. Called by the guest's first process before the
/// program starts: the socket is listening when it looks for it.
pub fn start() {
    if !crate::hostfs::remote() {
        eprintln!("elfo: --gui needs the sandbox (ELFO_SANDBOX is off): no windows");
        return;
    }
    if let Err(e) = server::start() {
        eprintln!("elfo: --gui: the compositor did not start (errno {})", -e);
    }
}
