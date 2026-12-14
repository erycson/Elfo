//! Native windows for Linux graphical programs (`--gui`), without VNC or a virtual machine.
//!
//! The guest talks Wayland to a compositor that runs inside the container, in a hidden process
//! of the tree (`server`): it reads the clients' shared memory and copies each frame into a
//! section it shares with the window server (`host`), which runs outside the AppContainer in
//! the parent process and shows one Win32 window per Wayland window. Input goes back through a
//! pipe. The guest's bytes are only parsed inside the sandbox.

pub mod host;
mod keymap;
mod server;
mod wire;

/// Request to the window server (first byte).
pub const OPEN: u8 = 0;
/// A new shared buffer for a window, creating the window if needed.
pub const BUFFER: u8 = 1;
pub const PRESENT: u8 = 2;
pub const TITLE: u8 = 3;
pub const DESTROY: u8 = 4;
pub const ACTION: u8 = 5;

/// `BUFFER` flags: the client chose this size (the window follows it).
pub const FIT: u32 = 1;
/// The program draws its own frame: a window without the Windows one.
pub const BORDERLESS: u32 = 2;
/// A menu or tooltip over its parent.
pub const POPUP: u32 = 4;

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

/// State bits of `E_CONFIGURE`.
pub const MAXIMIZED: u32 = 1;
pub const FULL: u32 = 2;

/// Directory of the Wayland socket (`XDG_RUNTIME_DIR`) and its name (`WAYLAND_DISPLAY`).
pub const RUNTIME_DIR: &str = "/tmp/.elfo-gui";
pub const DISPLAY: &str = "wayland-0";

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
