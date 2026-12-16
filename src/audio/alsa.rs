//! The sound card of a container given `/dev/snd`, as the kernel's ALSA devices, for programs
//! that speak ALSA and not PulseAudio: one card whose PCM device plays and records through the
//! default devices of Windows, and whose mixer is theirs.

mod ctl;
mod pcm;
mod refine;

pub use ctl::Ctl;
pub use pcm::Pcm;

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

/// `d_type` of a directory and of a regular file.
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;

/// The device nodes of the card.
#[derive(Clone, Copy, PartialEq)]
pub enum Node {
    Control,
    Playback,
    Capture,
}

pub const NODES: [Node; 3] = [Node::Control, Node::Playback, Node::Capture];

impl Node {
    pub fn name(self) -> &'static str {
        match self {
            Node::Control => "controlC0",
            Node::Playback => "pcmC0D0p",
            Node::Capture => "pcmC0D0c",
        }
    }

    fn minor(self) -> u32 {
        match self {
            Node::Control => 0,
            Node::Playback => 16,
            Node::Capture => 24,
        }
    }

    pub fn rdev(self) -> u64 {
        u64::from(MAJOR << 8 | self.minor())
    }
}

/// An open device of the card.
pub enum Sound {
    Control(Ctl),
    Pcm(Pcm),
}

pub fn enabled() -> bool {
    limits::get("sound").is_some()
}

/// The node at `guest`, in a container that was given the card.
pub fn node(guest: &str) -> Option<Node> {
    let name = guest.strip_prefix("/dev/snd/")?;
    enabled().then_some(())?;
    NODES.into_iter().find(|n| n.name() == name)
}

pub fn open(node: Node, flags: u64) -> i64 {
    let sound = match node {
        Node::Control => Sound::Control(Ctl::default()),
        Node::Playback => Sound::Pcm(Pcm::new(false)),
        Node::Capture => Sound::Pcm(Pcm::new(true)),
    };
    files::open_sound(sound, flags)
}

impl Sound {
    pub fn name(&self) -> String {
        let node = match self {
            Sound::Control(_) => Node::Control,
            Sound::Pcm(p) if p.capture => Node::Capture,
            Sound::Pcm(_) => Node::Playback,
        };
        format!("/dev/snd/{}", node.name())
    }

    pub fn rdev(&self) -> u64 {
        match self {
            Sound::Control(_) => Node::Control.rdev(),
            Sound::Pcm(p) if p.capture => Node::Capture.rdev(),
            Sound::Pcm(_) => Node::Playback.rdev(),
        }
    }

    /// (can read, can write) for `poll`.
    pub fn ready(&self) -> (bool, bool) {
        match self {
            Sound::Control(c) => (c.ready(), false),
            Sound::Pcm(p) => p.ready(),
        }
    }

    pub fn read(&self, buf: &mut [u8], without_wait: bool) -> i64 {
        match self {
            Sound::Control(c) => c.read(buf, without_wait),
            Sound::Pcm(p) if p.capture => p.read_write(buf, without_wait),
            Sound::Pcm(_) => -EBADF,
        }
    }

    pub fn write(&self, data: &[u8], without_wait: bool) -> i64 {
        match self {
            Sound::Pcm(p) if !p.capture => p.read_write(&mut data.to_vec(), without_wait),
            _ => -EBADF,
        }
    }

    /// The RAM file `mmap` at `offset` gives: the ring of a PCM device. The status and control
    /// pages are not offered (`alsa-lib` then asks with `SYNC_PTR`).
    pub fn mapping(&self, offset: u64) -> Result<Arc<RamNode>, i64> {
        match self {
            Sound::Pcm(p) if offset == 0 => Ok(Arc::clone(&p.ring)),
            _ => Err(-ENXIO),
        }
    }

    pub fn ioctl(&self, request: u64, arg: u64, without_wait: bool) -> i64 {
        let (kind, nr) = ((request >> 8 & 0xff) as u8, request & 0xff);
        match self {
            Sound::Control(c) if kind == b'U' => c.ioctl(nr, arg),
            Sound::Pcm(p) if kind == b'A' => p.ioctl(nr, arg, without_wait),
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
    info[204..208].copy_from_slice(&1u32.to_le_bytes());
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
        names.extend(NODES.iter().map(|n| (n.name(), DT_DIR)));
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
    let node = NODES.into_iter().find(|n| n.name() == name)?;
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
            ("version", DT_REG),
        ]),
        ["cards"] => text(format!(
            " 0 [{CARD_ID:<15}]: elfo - {CARD_NAME}\n                      {CARD_NAME}\n"
        )),
        ["devices"] => text(
            "  0: [ 0]   : control\n 16: [ 0- 0]: digital audio playback\n\
             \x2024: [ 0- 0]: digital audio capture\n"
                .into(),
        ),
        ["pcm"] => text(format!(
            "00-00: {CARD_ID} : {CARD_NAME} : playback 1 : capture 1\n"
        )),
        ["version"] => text("Advanced Linux Sound Architecture Driver Version k6.1.0.\n".into()),
        ["card0"] => dir(vec![("id", DT_REG)]),
        ["card0", "id"] => text(format!("{CARD_ID}\n")),
        _ => None,
    }
}
