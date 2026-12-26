//! The sound card of a container given `/dev/snd`, as the kernel's ALSA devices, for programs
//! that speak ALSA and not PulseAudio: one card whose PCM device plays and records through the
//! default devices of Windows, and whose mixer is theirs.

mod card;
mod ctl;
mod midi;
mod pcm;
mod pump;
mod refine;
mod timer;

pub use card::KEPT;

pub use card::release_abandoned;
pub use ctl::Ctl;
pub use midi::Midi;
pub use pcm::Pcm;
pub use timer::Timer;

use crate::files;
use crate::procfs::Entry;
use crate::ram::RamNode;
use crate::sys::errno::*;
use crate::{limits, mem};
use std::sync::Arc;

const CARD_ID: &str = "Elfo";
const CARD_NAME: &str = "Elfo Windows Audio";
/// The major number of the sound devices.
const MAJOR: u32 = 116;
/// The group of the device nodes (`audio` on the usual Linux hosts).
pub const GROUP: u32 = 29;

/// `d_type` of a directory and of a regular file.
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;

/// The device nodes of the card.
#[derive(Clone, Copy, PartialEq)]
pub enum Node {
    Control,
    Playback,
    Capture,
    Timer,
    Seq,
    RawMidi,
}

const NODES: [Node; 6] = [
    Node::Control,
    Node::Playback,
    Node::Capture,
    Node::Timer,
    Node::Seq,
    Node::RawMidi,
];

/// The nodes there are: raw MIDI only when Windows has a MIDI device.
pub fn nodes() -> impl Iterator<Item = Node> {
    let midi = midi::present();
    NODES
        .into_iter()
        .filter(move |&n| n != Node::RawMidi || midi)
}

impl Node {
    pub fn name(self) -> &'static str {
        match self {
            Node::Control => "controlC0",
            Node::Playback => "pcmC0D0p",
            Node::Capture => "pcmC0D0c",
            Node::Timer => "timer",
            Node::Seq => "seq",
            Node::RawMidi => "midiC0D0",
        }
    }

    fn minor(self) -> u32 {
        match self {
            Node::Control => 0,
            Node::Playback => 16,
            Node::Capture => 24,
            Node::Timer => 33,
            Node::Seq => 1,
            Node::RawMidi => 8,
        }
    }

    pub fn rdev(self) -> u64 {
        u64::from(MAJOR << 8 | self.minor())
    }
}

/// An open device of the card.
pub enum Sound {
    Control(Ctl),
    Pcm(Arc<Pcm>),
    Timer(Timer),
    /// The sequencer or the raw MIDI device.
    Midi(Midi),
}

/// The words of a descriptor on its way to another process (`SCM_RIGHTS`).
const CONTROL: u64 = 0;
const SUBSCRIBED: u64 = 0x10;

pub fn enabled() -> bool {
    limits::get("sound").is_some()
}

/// The node at `guest`, in a container that was given the card.
pub fn node(guest: &str) -> Option<Node> {
    let name = guest.strip_prefix("/dev/snd/")?;
    enabled().then_some(())?;
    let node = NODES.into_iter().find(|n| n.name() == name)?;
    (node != Node::RawMidi || midi::present()).then_some(node)
}

pub fn open(node: Node, flags: u64) -> i64 {
    if !crate::cred::may_use_group_device(GROUP) {
        return -EACCES;
    }
    let without_wait = flags & files::O_NONBLOCK != 0;
    let pcm = |capture| {
        let stream = if flags & files::O_APPEND != 0 {
            Pcm::attach(capture)
        } else {
            Pcm::new(capture, without_wait)
        };
        stream.map(Sound::Pcm)
    };
    let sound = match node {
        Node::Control => Ok(Sound::Control(Ctl::default())),
        Node::Playback => pcm(false),
        Node::Capture => pcm(true),
        Node::Timer => Timer::new().map(Sound::Timer),
        Node::Seq => Midi::seq().map(Sound::Midi),
        Node::RawMidi => {
            // `O_ACCMODE`: read only, write only or both.
            let directions = match flags & 3 {
                0 => 2,
                1 => 1,
                _ => 3,
            };
            Midi::raw(directions, without_wait).map(Sound::Midi)
        }
    };
    sound.map_or_else(|e| e, |s| files::open_sound(s, flags))
}

impl Sound {
    fn node(&self) -> Node {
        match self {
            Sound::Control(_) => Node::Control,
            Sound::Pcm(p) if p.capture => Node::Capture,
            Sound::Pcm(_) => Node::Playback,
            Sound::Timer(_) => Node::Timer,
            Sound::Midi(m) if m.raw => Node::RawMidi,
            Sound::Midi(_) => Node::Seq,
        }
    }

    pub fn name(&self) -> String {
        format!("/dev/snd/{}", self.node().name())
    }

    pub fn rdev(&self) -> u64 {
        self.node().rdev()
    }

    /// What `SCM_RIGHTS` carries: what it is and the file of its state.
    pub fn export(&self) -> (u64, u64) {
        match self {
            Sound::Control(c) => (CONTROL | if c.subscribed() { SUBSCRIBED } else { 0 }, 0),
            Sound::Pcm(p) => (self.node().minor().into(), p.export()),
            Sound::Timer(t) => (self.node().minor().into(), t.export()),
            Sound::Midi(m) => (self.node().minor().into(), m.export()),
        }
    }

    /// Before the descriptor goes to another container, which `root` is.
    pub fn send_away(&self, root: u32) {
        match self {
            Sound::Control(_) => {}
            Sound::Pcm(p) => p.send_away(root),
            Sound::Timer(t) => t.send_away(root),
            Sound::Midi(m) => m.send_away(root),
        }
    }

    pub fn import(what: u64, no: u64) -> Sound {
        let is = |node: Node| what == u64::from(node.minor());
        if is(Node::Playback) || is(Node::Capture) {
            Sound::Pcm(Pcm::import(is(Node::Capture), no))
        } else if is(Node::Seq) || is(Node::RawMidi) {
            Sound::Midi(Midi::import(is(Node::RawMidi), no))
        } else if is(Node::Timer) {
            Sound::Timer(Timer::import(no))
        } else {
            let ctl = Ctl::default();
            if what & SUBSCRIBED != 0 {
                ctl.subscribe();
            }
            Sound::Control(ctl)
        }
    }

    /// (can read, can write) for `poll`.
    pub fn ready(&self) -> (bool, bool) {
        match self {
            Sound::Control(c) => (c.ready(), false),
            Sound::Pcm(p) => p.ready(),
            Sound::Timer(t) => (t.ready(), false),
            Sound::Midi(m) => m.ready(),
        }
    }

    pub fn read(&self, buf: &mut [u8], without_wait: bool) -> i64 {
        match self {
            Sound::Control(c) => c.read(buf, without_wait),
            Sound::Pcm(p) if p.capture => p.read_write(buf, without_wait),
            Sound::Pcm(_) => -EBADF,
            Sound::Timer(t) => t.read(buf, without_wait),
            Sound::Midi(m) => m.read(buf, without_wait),
        }
    }

    pub fn write(&self, data: &[u8], without_wait: bool) -> i64 {
        match self {
            Sound::Pcm(p) if !p.capture => p.read_write(&mut data.to_vec(), without_wait),
            Sound::Midi(m) => m.write(data, without_wait),
            _ => -EBADF,
        }
    }

    /// The RAM file and the offset in it that `mmap` at `offset` gives: the ring of a PCM
    /// device and its status and control pages.
    pub fn mapping(&self, offset: u64) -> Result<(Arc<RamNode>, u64), i64> {
        match self {
            Sound::Pcm(p) => pcm::mapping(p, offset),
            _ => Err(-ENXIO),
        }
    }

    pub fn ioctl(&self, request: u64, arg: u64, without_wait: bool) -> i64 {
        let (kind, nr) = ((request >> 8 & 0xff) as u8, request & 0xff);
        match self {
            Sound::Control(c) if kind == b'U' => c.ioctl(nr, arg),
            Sound::Pcm(p) if kind == b'A' => p.ioctl(nr, arg, without_wait),
            Sound::Timer(t) if kind == b'T' => t.ioctl(nr, arg),
            Sound::Midi(m) if kind == if m.raw { b'W' } else { b'S' } => m.ioctl(request, arg),
            _ => -ENOTTY,
        }
    }
}

/// Copies a text into a field, ending it with a NUL.
fn put_text(to: &mut [u8], text: &str) {
    let n = text.len().min(to.len().saturating_sub(1));
    to[..n].copy_from_slice(&text.as_bytes()[..n]);
    to[n..].fill(0);
}

/// Fills a `struct snd_pcm_info`.
fn pcm_info(arg: u64, capture: bool) {
    // SAFETY: the guest's structure of 288 bytes.
    let info = unsafe { mem::slice_mut(arg, 288) };
    info.fill(0);
    info[8..12].copy_from_slice(&u32::from(capture).to_le_bytes());
    put_text(&mut info[16..80], CARD_ID);
    put_text(&mut info[80..160], CARD_NAME);
    put_text(&mut info[160..192], "subdevice #0");
    // Subdevices, and those free.
    info[200..204].copy_from_slice(&1u32.to_le_bytes());
    let free = card::holder(capture).is_none();
    info[204..208].copy_from_slice(&u32::from(free).to_le_bytes());
}

fn dir(names: Vec<(&str, u8)>) -> Option<Entry> {
    Some(Entry::Dir(
        names.into_iter().map(|n| (n.0.to_string(), n.1)).collect(),
    ))
}

fn text(t: String) -> Option<Entry> {
    Some(Entry::File(t.into_bytes()))
}

/// `/sys/class/sound` and what is below it.
pub fn class(rest: &str) -> Option<Entry> {
    if rest.is_empty() {
        let mut names = vec![("card0", DT_DIR)];
        names.extend(nodes().map(|n| (n.name(), DT_DIR)));
        return dir(names);
    }
    let (name, file) = rest.split_once('/').unwrap_or((rest, ""));
    if name == "card0" {
        return match file {
            "" => dir(vec![("id", DT_REG), ("number", DT_REG), ("uevent", DT_REG)]),
            "id" => text(format!("{CARD_ID}\n")),
            "number" => text("0\n".into()),
            "uevent" => text(String::new()),
            _ => None,
        };
    }
    let node = nodes().find(|n| n.name() == name)?;
    match file {
        "" => dir(vec![("dev", DT_REG), ("uevent", DT_REG)]),
        "dev" => text(format!("{MAJOR}:{}\n", node.minor())),
        "uevent" => text(format!(
            "MAJOR={MAJOR}\nMINOR={}\nDEVNAME=snd/{}\n",
            node.minor(),
            node.name()
        )),
        _ => None,
    }
}

/// `/proc/asound`: Docker hides it from a container that is not privileged.
pub fn proc(rest: &[&str]) -> Option<Entry> {
    let hidden = limits::get("privileged").is_none();
    match rest {
        [] if hidden => dir(Vec::new()),
        _ if hidden => None,
        [] => dir(vec![
            ("card0", DT_DIR),
            ("cards", DT_REG),
            ("devices", DT_REG),
            ("pcm", DT_REG),
            ("seq", DT_DIR),
            ("timers", DT_REG),
            ("version", DT_REG),
        ]),
        ["cards"] => text(format!(
            " 0 [{CARD_ID:<15}]: USB-Audio - {CARD_NAME}\n                      {CARD_NAME}\n"
        )),
        ["devices"] => {
            let mut t = String::from("  0: [ 0]   : control\n  1:        : sequencer\n");
            if midi::present() {
                t += "  8: [ 0- 0]: raw midi\n";
            }
            t += " 16: [ 0- 0]: digital audio playback\n\
                  \x2024: [ 0- 0]: digital audio capture\n 33:        : timer\n";
            text(t)
        }
        ["pcm"] => text(format!(
            "00-00: {CARD_ID} : {CARD_NAME} : playback 1 : capture 1\n"
        )),
        ["seq"] => dir(vec![("clients", DT_REG)]),
        ["seq", "clients"] => text(midi::proc(0)),
        ["timers"] => text(
            "G0: system timer : 4000.000us (10000000 ticks)\n\
             P0-0-0: PCM playback 0-0-0 : SLAVE\nP0-0-1: PCM capture 0-0-1 : SLAVE\n"
                .into(),
        ),
        ["version"] => text("Advanced Linux Sound Architecture Driver Version k6.1.0.\n".into()),
        ["card0"] if midi::present() => dir(vec![("id", DT_REG), ("midi0", DT_REG)]),
        ["card0"] => dir(vec![("id", DT_REG)]),
        ["card0", "midi0"] if midi::present() => text(midi::proc(1)),
        ["card0", "id"] => text(format!("{CARD_ID}\n")),
        _ => None,
    }
}
