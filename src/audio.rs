//! Sound for Linux programs: a server of PulseAudio's native protocol inside the container, in a
//! hidden process of the tree (`server`), that plays and records through Windows (`host`, WASAPI)
//! in the parent process, outside the AppContainer. The guest's bytes are only parsed inside the
//! sandbox.

mod aec;
pub mod alsa;
mod dsp;
pub mod host;
pub mod midi;
mod pcm;
mod server;
mod wire;

/// Requests to the Windows side (first byte, then the stream).
const OPEN: u8 = 0;
const WRITE: u8 = 1;
const READ: u8 = 2;
const START: u8 = 3;
const STOP: u8 = 4;
const RESET: u8 = 5;
const CLOSE: u8 = 6;
/// The rate and channels Windows mixes at.
const INFO: u8 = 7;
/// The volume of a device (the stream number says which: 1 records), and changes to it.
const MIXER: u8 = 8;
const MIXER_VOLUME: u8 = 9;
const MIXER_MUTE: u8 = 10;
/// The stream may be used by other containers from now on: its descriptor goes to one.
const OFFER: u8 = 11;

/// Set in the numbers of the streams of the ALSA devices, apart from those of the server.
const ALSA_STREAM: u32 = 0x8000_0000;

/// `OPEN`: the stream records.
const CAPTURE: u32 = 1;
/// With `CAPTURE`: it records the output, not the microphone.
const LOOPBACK: u32 = 2;

/// Where the server listens (`PULSE_SERVER`).
pub const SOCKET: &str = "/tmp/.elfo-audio/native";

/// The first byte of a request about MIDI (see [`midi`]).
pub const MIDI: u8 = 0xf0;

/// Where `module-dbus-protocol` listens (`PULSE_DBUS_SERVER`).
pub const DBUS_SOCKET: &str = "/tmp/.elfo-audio/dbus-socket";

/// What a container may do with sound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    /// `--gui`: programs are heard; there is no microphone.
    Play,
    /// `--device /dev/snd`, or the PulseAudio socket of the host mounted: the microphone too.
    Record,
}

/// Starts the sound server if this container was given sound.
pub fn start_from_limits() {
    let access = match crate::limits::get("audio").as_deref() {
        Some("record") => Access::Record,
        Some(_) => Access::Play,
        None => return,
    };
    let also = crate::limits::get("audio_sockets").unwrap_or_default();
    let also: Vec<&str> = also.split(';').filter(|s| !s.is_empty()).collect();
    start(access, &also);
}

/// Starts the sound server of this container, listening at [`SOCKET`] and at `also`. Called by
/// the guest's first process before the program starts.
fn start(access: Access, also: &[&str]) {
    if !crate::hostfs::remote() {
        eprintln!("elfo: sound needs the sandbox (ELFO_SANDBOX is off)");
        return;
    }
    if let Err(e) = server::start(access, also) {
        eprintln!("elfo: the sound server did not start (errno {})", -e);
    }
}
