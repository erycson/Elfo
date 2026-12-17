//! The server of PulseAudio's native protocol, as `libpulse` speaks it (version 32, without
//! samples from the client may be in shared memory or a memfd). The sink of Windows, its default
//! output, and for containers that may record, the source of its default input; the modules add
//! virtual devices to them (`graph`).

mod dbus;
mod effect;
mod equalizer;
mod graph;

use super::dsp::Conv;
use super::wire::{INVALID, Reader, Writer};
use super::*;
use crate::files;
use crate::files::ops::AT_FDCWD;
use crate::sys::{network, wait};
use graph::HARDWARE;
use std::collections::{BTreeMap, HashMap, VecDeque};

const EAGAIN: i64 = 11;
const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;

/// The protocol version answered: the client speaks the lower of the two.
const VERSION: u32 = 32;
/// Header of a packet: length, channel, offset (two words), flags.
const HEADER: usize = 20;
const MAX_PACKET: usize = 4 << 20;
/// A client that does not read is dropped past this.
const MAX_QUEUED: usize = 8 << 20;
/// Most that waits in a playback stream.
const MAX_LENGTH: u32 = 4 << 20;
/// 100% of a volume.
const NORMAL: u32 = 0x10000;
const SINK: &str = "elfo_output";
const SOURCE: &str = "elfo_input";
/// Most a sample of the cache holds.
const SAMPLE_CACHE_MAX: usize = 16 << 20;
/// Flags of a packet about shared memory.
const SHM_DATA: u32 = 0x8000_0000;
const SHM_RELEASE: u32 = 0x4000_0000;
const SHM_MEMFD: u32 = 0x2000_0000;
const SHM_MASK: u32 = 0xff00_0000;
/// Bits of the version word of `AUTH`.
const OFFERS_SHM: u32 = 0x8000_0000;
const OFFERS_MEMFD: u32 = 0x4000_0000;

// Commands of the protocol.
const ERROR: u32 = 0;
const REPLY: u32 = 2;
const CREATE_PLAYBACK: u32 = 3;
const DELETE_PLAYBACK: u32 = 4;
const CREATE_RECORD: u32 = 5;
const DELETE_RECORD: u32 = 6;
const EXIT: u32 = 7;
const AUTH: u32 = 8;
const SET_CLIENT_NAME: u32 = 9;
const LOOKUP_SINK: u32 = 10;
const LOOKUP_SOURCE: u32 = 11;
const DRAIN: u32 = 12;
const STAT: u32 = 13;
const PLAYBACK_LATENCY: u32 = 14;
const CREATE_UPLOAD: u32 = 15;
const DELETE_UPLOAD: u32 = 16;
const FINISH_UPLOAD: u32 = 17;
const PLAY_SAMPLE: u32 = 18;
const REMOVE_SAMPLE: u32 = 19;
const SERVER_INFO: u32 = 20;
const SINK_INFO: u32 = 21;
const SINK_LIST: u32 = 22;
const SOURCE_INFO: u32 = 23;
const SOURCE_LIST: u32 = 24;
const MODULE_INFO: u32 = 25;
const MODULE_LIST: u32 = 26;
const CLIENT_INFO: u32 = 27;
const CLIENT_LIST: u32 = 28;
const SINK_INPUT_INFO: u32 = 29;
const SINK_INPUT_LIST: u32 = 30;
const SOURCE_OUTPUT_INFO: u32 = 31;
const SOURCE_OUTPUT_LIST: u32 = 32;
const SAMPLE_INFO: u32 = 33;
const SAMPLE_LIST: u32 = 34;
const SUBSCRIBE: u32 = 35;
const SET_SINK_VOLUME: u32 = 36;
const SET_SINK_INPUT_VOLUME: u32 = 37;
const SET_SOURCE_VOLUME: u32 = 38;
const SET_SINK_MUTE: u32 = 39;
const SET_SOURCE_MUTE: u32 = 40;
const CORK_PLAYBACK: u32 = 41;
const FLUSH_PLAYBACK: u32 = 42;
const TRIGGER_PLAYBACK: u32 = 43;
const SET_DEFAULT_SINK: u32 = 44;
const SET_DEFAULT_SOURCE: u32 = 45;
const SET_PLAYBACK_NAME: u32 = 46;
const SET_RECORD_NAME: u32 = 47;
const KILL_CLIENT: u32 = 48;
const KILL_SINK_INPUT: u32 = 49;
const KILL_SOURCE_OUTPUT: u32 = 50;
const LOAD_MODULE: u32 = 51;
const UNLOAD_MODULE: u32 = 52;
const RECORD_LATENCY: u32 = 57;
const CORK_RECORD: u32 = 58;
const FLUSH_RECORD: u32 = 59;
const PREBUF: u32 = 60;
const REQUEST: u32 = 61;
const UNDERFLOW: u32 = 63;
const PLAYBACK_KILLED: u32 = 64;
const RECORD_KILLED: u32 = 65;
const SUBSCRIBE_EVENT: u32 = 66;
const MOVE_SINK_INPUT: u32 = 67;
const MOVE_SOURCE_OUTPUT: u32 = 68;
const SET_SINK_INPUT_MUTE: u32 = 69;
const SUSPEND_SINK: u32 = 70;
const SUSPEND_SOURCE: u32 = 71;
const SET_PLAYBACK_ATTR: u32 = 72;
const SET_RECORD_ATTR: u32 = 73;
const PLAYBACK_RATE: u32 = 74;
const RECORD_RATE: u32 = 75;
const RECORD_PROPLIST: u32 = 80;
const PLAYBACK_PROPLIST: u32 = 81;
const CLIENT_PROPLIST: u32 = 82;
const PLAYBACK_STREAM_MOVED: u32 = 78;
const RECORD_STREAM_MOVED: u32 = 79;
const REMOVE_CLIENT_PROPLIST: u32 = 85;
const STARTED: u32 = 86;
const CARD_LIST: u32 = 89;
const SET_SOURCE_OUTPUT_VOLUME: u32 = 98;
const SET_SOURCE_OUTPUT_MUTE: u32 = 99;
const REGISTER_MEMFD: u32 = 103;

// Errors of the protocol.
const ACCESS: u32 = 1;
const INVALID_ARGUMENT: u32 = 3;
const NO_ENTITY: u32 = 5;
const INTERNAL: u32 = 10;
const MODULE_FAILED: u32 = 14;
const NOT_SUPPORTED: u32 = 19;

// Facilities and types of a subscription event.
const ON_SINK: u32 = 0;
const ON_SOURCE: u32 = 1;
const ON_SINK_INPUT: u32 = 2;
const ON_SOURCE_OUTPUT: u32 = 3;
const ON_MODULE: u32 = 4;
const ON_SAMPLE: u32 = 6;
const ON_SERVER: u32 = 7;
const NEW: u32 = 0;
const CHANGE: u32 = 0x10;
const REMOVE: u32 = 0x20;

type Proplist = Vec<(String, Vec<u8>)>;

/// A request to the Windows side; what follows the 1 of success.
pub(super) fn host(op: u8, id: u32, words: &[u32], samples: &[u8]) -> Option<Vec<u8>> {
    let mut m = vec![op];
    for v in std::iter::once(&id).chain(words) {
        m.extend_from_slice(&v.to_le_bytes());
    }
    m.extend_from_slice(samples);
    let mut reply = crate::hostfs::audio(&m).ok()?;
    (reply.first() == Some(&1)).then(|| reply.split_off(1))
}

pub(super) fn le(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The speaker of Windows (a bit of the channel mask) of a PulseAudio channel position.
fn speaker(position: u8) -> Option<u32> {
    Some(match position {
        1 => 0x1,
        2 => 0x2,
        0 | 3 => 0x4,
        7 => 0x8,
        5 => 0x10,
        6 => 0x20,
        8 => 0x40,
        9 => 0x80,
        4 => 0x100,
        10 => 0x200,
        11 => 0x400,
        _ => return None,
    })
}

/// The default layout of so many channels, as PulseAudio positions.
pub(super) fn default_map(channels: u8) -> Vec<u8> {
    match channels {
        1 => vec![0],
        2 => vec![1, 2],
        3 => vec![1, 2, 3],
        4 => vec![1, 2, 5, 6],
        5 => vec![1, 2, 3, 5, 6],
        6 => vec![1, 2, 3, 7, 5, 6],
        8 => vec![1, 2, 3, 7, 5, 6, 10, 11],
        n => (0..n).map(|i| 12 + i).collect(),
    }
}

/// The layout of a stream's samples, and where each of them goes in a frame of Windows, which
/// orders them by speaker.
#[derive(Clone)]
pub(super) struct Layout {
    format: u8,
    rate: u32,
    map: Vec<u8>,
    pub(super) mask: u32,
    /// The channel of the guest at each place of the frame of Windows.
    order: Vec<usize>,
}

impl Layout {
    pub(super) fn new(format: u8, channels: u8, rate: u32, map: &[u8]) -> Option<Layout> {
        pcm::size(format)?;
        if channels == 0 || channels > 32 || rate == 0 || rate > 768_000 {
            return None;
        }
        let map = if map.len() == usize::from(channels) {
            map.to_vec()
        } else {
            default_map(channels)
        };
        let mut order: Vec<usize> = (0..map.len()).collect();
        let bits: Option<Vec<u32>> = map.iter().map(|&p| speaker(p)).collect();
        let mut mask = 0;
        if let Some(bits) = bits {
            mask = bits.iter().fold(0, |a, b| a | b);
            if mask.count_ones() as usize == map.len() {
                order.sort_by_key(|&i| bits[i]);
            } else {
                mask = 0;
            }
        }
        Some(Layout {
            format,
            rate,
            map,
            mask,
            order,
        })
    }

    fn channels(&self) -> usize {
        self.map.len()
    }

    /// Bytes of a frame of the guest.
    fn frame(&self) -> usize {
        pcm::size(self.format).unwrap_or(1) * self.channels()
    }

    /// Bytes of so many milliseconds.
    fn bytes(&self, ms: u32) -> u32 {
        (u64::from(self.rate) * u64::from(ms) / 1000) as u32 * self.frame() as u32
    }

    fn microseconds(&self, frames: u64) -> u64 {
        frames * 1_000_000 / u64::from(self.rate)
    }

    /// The gain of each channel: PulseAudio's volumes are the cube root of the amplitude.
    fn gains(&self, volume: &[u32], device: &[u32], muted: bool) -> Vec<f32> {
        let linear = |v: u32| (f64::from(v) / f64::from(NORMAL)).powi(3) as f32;
        (0..self.channels())
            .map(|c| {
                let of = |list: &[u32]| list.get(c).or(list.first()).map_or(1.0, |&v| linear(v));
                if muted { 0.0 } else { of(volume) * of(device) }
            })
            .collect()
    }

    /// Samples of the guest as floats, in its order, with a gain for each channel.
    fn floats(&self, guest: &[u8], gains: &[f32]) -> Vec<f32> {
        guest
            .chunks_exact(pcm::size(self.format).unwrap_or(1))
            .enumerate()
            .map(|(k, b)| pcm::decode(self.format, b) * gains[k % gains.len()])
            .collect()
    }

    /// Frames of the guest as floats in the order of Windows.
    pub(super) fn to_windows(&self, guest: &[u8], gains: &[f32]) -> Vec<u8> {
        let sample = pcm::size(self.format).unwrap_or(1);
        let mut out = Vec::with_capacity(guest.len() / sample * 4);
        for frame in guest.chunks_exact(self.frame()) {
            for &c in &self.order {
                let v = pcm::decode(self.format, &frame[c * sample..][..sample]) * gains[c];
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    /// Floats of Windows as frames of the guest.
    pub(super) fn to_guest(&self, windows: &[u8], gains: &[f32], out: &mut Vec<u8>) {
        let mut values = vec![0f32; self.channels()];
        for frame in windows.chunks_exact(self.channels() * 4) {
            for (&c, v) in self.order.iter().zip(frame.as_chunks::<4>().0) {
                values[c] = f32::from_le_bytes(*v) * gains[c];
            }
            for &v in &values {
                pcm::encode(self.format, v, out);
            }
        }
    }
}

struct Playback {
    /// None for a sample played from the cache.
    client: Option<usize>,
    sink: u32,
    /// Into the layout of a sink mixed here.
    conv: Option<Conv>,
    /// What the monitor of the output hears of it, when it is not recorded from Windows.
    tap: Option<Conv>,
    layout: Layout,
    proplist: Proplist,
    volume: Vec<u32>,
    muted: bool,
    corked: bool,
    queue: VecDeque<u8>,
    /// Bytes asked of the client and not yet received.
    requested: u32,
    target: u32,
    prebuffer: u32,
    minimum: u32,
    /// Frames of the buffer of Windows.
    buffer: u32,
    /// Frames waiting in it.
    padding: u32,
    playing: bool,
    /// Play what there is without waiting for the prebuffer.
    triggered: bool,
    drain: Option<u32>,
    written: u64,
    read: u64,
}

impl Playback {
    fn waiting(&self) -> u32 {
        self.queue.len() as u32 + self.padding * self.layout.frame() as u32
    }

    /// Fills in what the client left to the server, and keeps the rest within what works.
    fn set_attributes(&mut self, max: u32, target: u32, prebuffer: u32, minimum: u32) {
        let frame = self.layout.frame() as u32;
        let whole = |v: u32| (v - v % frame).max(frame);
        let max = if max == 0 {
            MAX_LENGTH
        } else {
            max.min(MAX_LENGTH)
        };
        let target = if target == INVALID {
            self.layout.bytes(500)
        } else {
            target
        };
        self.target = whole(target.clamp(self.layout.bytes(30), max.max(self.layout.bytes(30))));
        let minimum = if minimum == INVALID {
            self.layout.bytes(20).min(self.target / 4)
        } else {
            minimum.min(self.target / 2)
        };
        self.minimum = whole(minimum);
        self.prebuffer = prebuffer.min(self.target.saturating_sub(self.minimum));
    }
}

struct Record {
    client: usize,
    source: u32,
    /// From the layout of a source mixed here, or of the stream it listens to; None for the
    /// microphone.
    conv: Option<Conv>,
    /// The one playback stream it hears (`pa_stream_set_monitor_stream`).
    direct: Option<u32>,
    /// It asks for the peaks of the signal, as level meters do.
    peaks: bool,
    layout: Layout,
    proplist: Proplist,
    volume: Vec<u32>,
    muted: bool,
    corked: bool,
    /// Bytes of a packet sent to the client.
    fragment: u32,
    ready: Vec<u8>,
    written: u64,
}

impl Playback {
    /// Moves what the mix needs for `n` frames into its converter and adds it to `block`; what
    /// was taken from the stream.
    fn feed(&mut self, n: usize, block: &mut [f32]) -> Vec<f32> {
        if !self.playing || self.corked {
            return Vec::new();
        }
        let Some(conv) = &mut self.conv else {
            return Vec::new();
        };
        let frame = self.layout.frame();
        let take = conv.wanted(n).min(self.queue.len() / frame) * frame;
        let gains = self.layout.gains(&self.volume, &[], self.muted);
        let samples: Vec<u8> = self.queue.drain(..take).collect();
        let floats = self.layout.floats(&samples, &gains);
        conv.push(&floats);
        self.read += take as u64;
        conv.mix(block);
        floats
    }
}

/// Gives the records that hear only the playback stream `id` what was taken from it.
fn direct(
    records: &mut HashMap<u32, Record>,
    clients: &mut [Option<Client>],
    id: u32,
    taken: &[f32],
) {
    for (&record, r) in records.iter_mut().filter(|r| r.1.direct == Some(id)) {
        if let Some(client) = clients[r.client].as_mut()
            && !r.corked
        {
            r.take(taken);
            r.send(record, client);
        }
    }
}

impl Record {
    /// Converts samples for the stream and keeps them to be sent.
    fn take(&mut self, samples: &[f32]) {
        let Some(conv) = &mut self.conv else {
            return;
        };
        conv.push(samples);
        let gains = self.layout.gains(&self.volume, &[], self.muted);
        for (k, v) in conv.drain().iter().enumerate() {
            pcm::encode(
                self.layout.format,
                v * gains[k % gains.len()],
                &mut self.ready,
            );
        }
    }

    /// Sends the whole fragments of what is ready.
    fn send(&mut self, id: u32, client: &mut Client) {
        let fragment = self.fragment as usize;
        let mut sent = 0;
        while self.ready.len() - sent >= fragment {
            client.send(id, &self.ready[sent..sent + fragment]);
            sent += fragment;
        }
        self.ready.drain(..sent);
        self.written += sent as u64;
    }
}

struct Client {
    fd: u64,
    input: Vec<u8>,
    output: Vec<u8>,
    version: u32,
    proplist: Proplist,
    /// Facilities whose events it asked for.
    subscribed: u32,
    /// Descriptors received and not yet claimed by a command.
    descriptors: VecDeque<u64>,
    /// The shared memory its samples come in, by its number.
    memory: HashMap<u32, u64>,
    /// A client of `module-simple-protocol`, which only sends and gets samples.
    raw: Option<Raw>,
}

#[derive(Clone, Copy)]
struct Raw {
    playback: Option<u32>,
}

impl Client {
    fn packet(&mut self, channel: u32, offset: u32, flags: u32, payload: &[u8]) {
        for v in [payload.len() as u32, channel, offset, 0, flags] {
            self.output.extend_from_slice(&v.to_be_bytes());
        }
        self.output.extend_from_slice(payload);
    }

    fn send(&mut self, channel: u32, payload: &[u8]) {
        match self.raw {
            Some(_) => self.output.extend_from_slice(payload),
            None => self.packet(channel, 0, 0, payload),
        }
    }

    /// A packet of the control channel: command, tag of the request, arguments.
    fn control(&mut self, command: u32, tag: u32, arguments: &Writer) {
        if self.raw.is_some() {
            return;
        }
        let mut w = Writer::default();
        w.u32(command).u32(tag);
        w.0.extend_from_slice(&arguments.0);
        self.send(INVALID, &w.0);
    }

    fn close(self) {
        files::close(self.fd);
        for fd in self
            .descriptors
            .into_iter()
            .chain(self.memory.into_values())
        {
            files::close(fd);
        }
    }

    /// The samples a packet refers to: block, number of the memory, offset and length.
    fn shared(&mut self, flags: u32, reference: &[u8]) -> Option<Vec<u8>> {
        let word = |k: usize| {
            let b = reference.get(k * 4..k * 4 + 4)?;
            Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        };
        let (number, offset, length) = (word(1)?, word(2)?, word(3)? as usize);
        if length > MAX_PACKET {
            return None;
        }
        let fd = match self.memory.get(&number) {
            Some(&fd) => fd,
            None if flags & SHM_MEMFD == 0 => {
                let path = format!("/dev/shm/pulse-shm-{number}");
                let fd = u64::try_from(files::open_at(AT_FDCWD, &path, 0, 0)).ok()?;
                self.memory.insert(number, fd);
                fd
            }
            None => return None,
        };
        let mut samples = vec![0; length];
        let got = files::pread(fd, offset.into(), &mut samples).ok()?;
        (got == length).then_some(samples)
    }
}

/// A sound kept in the server to be played by its name.
struct Sample {
    index: u32,
    name: String,
    layout: Layout,
    proplist: Proplist,
    data: Vec<u8>,
}

struct Upload {
    client: usize,
    sample: Sample,
    length: usize,
}

struct Server {
    access: Access,
    /// Rate and channels Windows mixes at.
    mix: (u32, u8),
    clients: Vec<Option<Client>>,
    playbacks: HashMap<u32, Playback>,
    records: HashMap<u32, Record>,
    /// Number of the next stream, of a client or of Windows.
    next: u32,
    sinks: BTreeMap<u32, graph::Sink>,
    sources: BTreeMap<u32, graph::Source>,
    default_sink: u32,
    default_source: u32,
    next_sink: u32,
    next_source: u32,
    modules: BTreeMap<u32, graph::Module>,
    next_module: u32,
    links: Vec<graph::Link>,
    fifos: Vec<graph::Fifo>,
    /// Sockets listened on, each with the module that made it.
    listeners: Vec<(u64, u32)>,
    /// What `module-simple-protocol` does with its connections, by module.
    simple: BTreeMap<u32, graph::Simple>,
    /// The connections of `module-dbus-protocol`, the modules whose sockets take them, and the
    /// equalizer's profiles.
    peers: Vec<dbus::Peer>,
    dbus_modules: Vec<u32>,
    profiles: BTreeMap<String, equalizer::Curve>,
    samples: BTreeMap<u32, Sample>,
    next_sample: u32,
    uploads: HashMap<u32, Upload>,
    /// The time the mix has reached.
    clock: Option<std::time::Instant>,
    /// The stream that records the output of Windows.
    loopback: Option<(u32, Conv)>,
}

fn listen_socket(domain: u64, address: &[u8]) -> Result<u64, i64> {
    let fd = network::socket(domain, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    let fd = u64::try_from(fd).map_err(|_| fd)?;
    let mut r = network::bind(fd, address.as_ptr() as u64, address.len() as u64);
    if r == 0 {
        r = network::listen(fd, 32);
    }
    if r != 0 {
        files::close(fd);
        return Err(r);
    }
    Ok(fd)
}

fn listen(path: &str) -> Result<u64, i64> {
    let mut address = (AF_UNIX as u16).to_le_bytes().to_vec();
    address.extend_from_slice(path.as_bytes());
    address.push(0);
    for (at, _) in path.match_indices('/').skip(1) {
        let _ = files::ops::mkdir(AT_FDCWD, &path[..at], 0o755);
    }
    let _ = files::ops::remove(AT_FDCWD, path, false);
    let fd = listen_socket(AF_UNIX, &address)?;
    // Programs of any user of the container may connect.
    crate::sys::chmod_at(AT_FDCWD, address[2..].as_ptr() as u64, 0o777);
    Ok(fd)
}

fn listen_tcp(address: std::net::Ipv4Addr, port: u16) -> Result<u64, i64> {
    let mut a = (AF_INET as u16).to_le_bytes().to_vec();
    a.extend(port.to_be_bytes());
    a.extend(address.octets());
    a.resize(16, 0);
    listen_socket(AF_INET, &a)
}

/// Creates the sockets and forks the server. The caller is the guest's first process.
pub fn start(access: Access, also: &[&str]) -> Result<(), i64> {
    let mut listeners = vec![listen(SOCKET)?];
    for path in also {
        listeners.push(listen(path)?);
    }
    let mut process = std::ptr::null_mut();
    match crate::process::clone_hidden(&mut process) {
        0 => {
            crate::threads::register_main();
            run(access, &listeners)
        }
        pid => {
            if pid > 0 {
                // SAFETY: the child's handle, which nobody waits on.
                unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
            }
            for fd in listeners {
                files::close(fd);
            }
            if pid < 0 { Err(pid) } else { Ok(()) }
        }
    }
}

fn run(access: Access, listeners: &[u64]) -> ! {
    // The program's standard input and output are not ours to keep open.
    if let Ok(null) = u64::try_from(files::open_at(AT_FDCWD, "/dev/null", 2, 0)) {
        files::dup2(null, 0);
        files::dup2(null, 1);
    }
    let mix =
        host(INFO, 0, &[], &[]).map_or((48_000, 2), |r| (le(&r, 0), le(&r, 4).clamp(1, 8) as u8));
    let mut server = Server {
        access,
        mix,
        clients: Vec::new(),
        playbacks: HashMap::new(),
        records: HashMap::new(),
        next: 0,
        sinks: BTreeMap::new(),
        sources: BTreeMap::new(),
        default_sink: HARDWARE,
        default_source: HARDWARE,
        next_sink: 1,
        next_source: 2,
        modules: BTreeMap::new(),
        next_module: 0,
        links: Vec::new(),
        fifos: Vec::new(),
        listeners: listeners.iter().map(|&fd| (fd, INVALID)).collect(),
        simple: BTreeMap::new(),
        peers: Vec::new(),
        dbus_modules: Vec::new(),
        profiles: dbus::saved_profiles(),
        samples: BTreeMap::new(),
        next_sample: 0,
        uploads: HashMap::new(),
        clock: None,
        loopback: None,
    };
    server.hardware();
    // A session bus may start after the module is loaded: its name is taken when it appears.
    let mut looked = std::time::Instant::now();
    let entry = |fd: u64, events: u16| {
        let mut p = [0u8; 8];
        p[..4].copy_from_slice(&(fd as i32).to_le_bytes());
        p[4..6].copy_from_slice(&events.to_le_bytes());
        p
    };
    loop {
        let listeners: Vec<u64> = server.listeners.iter().map(|l| l.0).collect();
        let mut polls: Vec<[u8; 8]> = listeners.iter().map(|&fd| entry(fd, POLLIN)).collect();
        let mut owners = Vec::new();
        for (i, c) in server.clients.iter().enumerate() {
            if let Some(c) = c {
                let writing = if c.output.is_empty() { 0 } else { POLLOUT };
                // A raw client is read as fast as its sound plays.
                let full = c.raw.and_then(|r| server.playbacks.get(&r.playback?));
                let reading = match full {
                    Some(p) if p.queue.len() >= p.target as usize => 0,
                    _ => POLLIN,
                };
                polls.push(entry(c.fd, reading | writing));
                owners.push(i);
            }
        }
        let first_peer = polls.len();
        for p in &server.peers {
            let writing = if p.output.is_empty() { 0 } else { POLLOUT };
            polls.push(entry(p.fd, POLLIN | writing));
        }
        // A program killed with a PCM device open is seen here, for the other containers.
        let wait = server.wait().min(500);
        wait::poll(polls.as_mut_ptr() as u64, polls.len() as u64, wait);
        let ready = |i: usize| u16::from_le_bytes([polls[i][6], polls[i][7]]);
        // From the last, as one that ends is taken out.
        for at in (0..polls.len() - first_peer).rev() {
            if ready(first_peer + at) & !POLLOUT != 0 {
                server.serve_peer(at);
            }
        }
        for (at, &fd) in listeners.iter().enumerate() {
            if ready(at) != 0 {
                server.accept(fd);
            }
        }
        for (at, &i) in owners.iter().enumerate() {
            if ready(listeners.len() + at) & !POLLOUT != 0 {
                server.receive(i);
            }
        }
        server.play();
        server.mix_up_to_now();
        server.record();
        for i in 0..server.clients.len() {
            server.flush(i);
        }
        if looked.elapsed().as_millis() >= 500 {
            server.join_session_bus();
            looked = std::time::Instant::now();
        }
        server.flush_peers();
        crate::audio::alsa::release_abandoned();
    }
}

impl Server {
    /// Milliseconds until the streams need attention; forever while all are idle.
    fn wait(&self) -> u64 {
        let playing = self
            .playbacks
            .values()
            .filter(|p| !p.corked && (p.playing || p.drain.is_some()))
            .map(|p| {
                let frames = u64::from(p.minimum) / p.layout.frame() as u64;
                p.layout.microseconds(frames) / 2000
            })
            .map(|ms| ms.clamp(3, 10));
        let recording = self.records.values().filter(|r| !r.corked).map(|_| 10);
        let mixing = self.mixing().then_some(10);
        playing
            .chain(recording)
            .chain(mixing)
            .min()
            .unwrap_or(u64::MAX)
    }

    fn accept(&mut self, listener: u64) {
        let fd = network::accept(listener, 0, 0, SOCK_NONBLOCK | SOCK_CLOEXEC);
        let Ok(fd) = u64::try_from(fd) else {
            return;
        };
        let module = self.listeners.iter().find(|l| l.0 == listener);
        if module.is_some_and(|l| self.dbus_modules.contains(&l.1)) {
            self.peers.push(dbus::Peer::new(fd));
            return;
        }
        let client = Client {
            fd,
            input: Vec::new(),
            output: Vec::new(),
            version: VERSION,
            proplist: Vec::new(),
            subscribed: 0,
            descriptors: VecDeque::new(),
            memory: HashMap::new(),
            raw: None,
        };
        let i = match self.clients.iter().position(Option::is_none) {
            Some(i) => {
                self.clients[i] = Some(client);
                i
            }
            None => {
                self.clients.push(Some(client));
                self.clients.len() - 1
            }
        };
        let module = self.listeners.iter().find(|l| l.0 == listener);
        if let Some(simple) = module.and_then(|l| self.simple.get(&l.1)) {
            let simple = simple.clone();
            self.start_raw(i, simple);
        }
    }

    /// The streams of a connection of `module-simple-protocol`.
    fn start_raw(&mut self, i: usize, simple: graph::Simple) {
        let proplist = vec![("media.name".to_string(), b"Simple protocol stream".to_vec())];
        let mut raw = Raw { playback: None };
        if let Some(c) = self.clients[i].as_mut() {
            c.raw = Some(raw);
        }
        if let Some(sink) = simple.sink {
            let id = self.next;
            self.next += 1;
            let mut p = Playback {
                client: Some(i),
                sink,
                conv: None,
                tap: None,
                volume: vec![NORMAL; simple.layout.channels()],
                layout: simple.layout.clone(),
                proplist: proplist.clone(),
                muted: false,
                corked: false,
                queue: VecDeque::new(),
                requested: 0,
                target: 0,
                prebuffer: 0,
                minimum: 0,
                buffer: 0,
                padding: 0,
                playing: false,
                triggered: true,
                drain: None,
                written: 0,
                read: 0,
            };
            p.set_attributes(0, INVALID, 0, INVALID);
            if self.attach(id, &mut p) {
                self.playbacks.insert(id, p);
                self.event(ON_SINK_INPUT, NEW, id);
                raw.playback = Some(id);
            }
        }
        if let Some(source) = simple.source {
            let id = self.next;
            self.next += 1;
            let layout = simple.layout;
            let mut record = Record {
                client: i,
                source,
                conv: None,
                direct: None,
                peaks: false,
                volume: vec![NORMAL; layout.channels()],
                fragment: fragment_of(&layout, INVALID),
                layout,
                proplist,
                muted: false,
                corked: false,
                ready: Vec::new(),
                written: 0,
            };
            if self.listen_to(id, &mut record) {
                self.records.insert(id, record);
                self.event(ON_SOURCE_OUTPUT, NEW, id);
            }
        }
        if let Some(c) = self.clients[i].as_mut() {
            c.raw = Some(raw);
        }
    }

    /// The end of what a raw client sends: what is queued still plays.
    fn end_raw(&mut self, i: usize) {
        let playback = self.clients[i].as_ref().and_then(|c| c.raw?.playback);
        if let Some(p) = playback.and_then(|id| self.playbacks.get_mut(&id)) {
            p.client = None;
            p.triggered = true;
        }
        self.drop_client(i);
    }

    fn drop_client(&mut self, i: usize) {
        if let Some(c) = self.clients[i].take() {
            c.close();
        }
        self.uploads.retain(|_, u| u.client != i);
        let playbacks: Vec<u32> = self
            .playbacks
            .iter()
            .filter(|(_, p)| p.client == Some(i))
            .map(|(&id, _)| id)
            .collect();
        for id in playbacks {
            self.remove_playback(id);
        }
        let records: Vec<u32> = self
            .records
            .iter()
            .filter(|(_, r)| r.client == i)
            .map(|(&id, _)| id)
            .collect();
        for id in records {
            self.remove_record(id);
        }
    }

    fn remove_playback(&mut self, id: u32) {
        if self.playbacks.remove(&id).is_some() {
            host(CLOSE, id, &[], &[]);
            self.event(ON_SINK_INPUT, REMOVE, id);
            self.kill_direct(id);
        }
    }

    /// Ends the records that hear only the playback stream `id`.
    fn kill_direct(&mut self, id: u32) {
        let records: Vec<(u32, usize)> = self
            .records
            .iter()
            .filter(|r| r.1.direct == Some(id))
            .map(|r| (*r.0, r.1.client))
            .collect();
        for (record, client) in records {
            self.tell(Some(client), RECORD_KILLED, record);
            self.remove_record(record);
        }
    }

    fn remove_record(&mut self, id: u32) {
        if self.records.remove(&id).is_some() {
            host(CLOSE, id, &[], &[]);
            self.event(ON_SOURCE_OUTPUT, REMOVE, id);
        }
    }

    fn event(&mut self, facility: u32, kind: u32, index: u32) {
        for c in self.clients.iter_mut().flatten() {
            if c.subscribed & (1 << facility) != 0 {
                let mut w = Writer::default();
                w.u32(facility | kind).u32(index);
                c.control(SUBSCRIBE_EVENT, INVALID, &w);
            }
        }
    }

    fn flush(&mut self, i: usize) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        while !c.output.is_empty() {
            let (at, len) = (c.output.as_ptr() as u64, c.output.len() as u64);
            let n = network::sendto(c.fd, at, len, MSG_DONTWAIT | MSG_NOSIGNAL, 0, 0);
            if n == -EAGAIN {
                break;
            }
            if n <= 0 {
                return self.drop_client(i);
            }
            c.output.drain(..n as usize);
        }
        if c.output.len() > MAX_QUEUED {
            self.drop_client(i);
        }
    }

    /// Reads what a client sent, with the descriptors that came along.
    fn take_in(&mut self, i: usize) -> Option<()> {
        let c = self.clients[i].as_mut()?;
        let mut chunk = vec![0u8; 65536];
        let mut control = [0u64; 32];
        let iov = [chunk.as_mut_ptr() as u64, chunk.len() as u64];
        // struct msghdr: name, its length, buffers, their count, control, its length, flags.
        let mut message = [
            0,
            0,
            iov.as_ptr() as u64,
            1,
            control.as_mut_ptr() as u64,
            size_of_val(&control) as u64,
            0,
        ];
        let n = network::recvmsg(c.fd, message.as_mut_ptr() as u64, MSG_DONTWAIT);
        if n == -EAGAIN {
            return Some(());
        }
        if n <= 0 {
            return None;
        }
        c.input.extend_from_slice(&chunk[..n as usize]);
        // One `SCM_RIGHTS` message: length, level and type, then the descriptors.
        // Level SOL_SOCKET (1) and type SCM_RIGHTS (1): credentials are not descriptors.
        let rights = control[1] == 1 | 1 << 32;
        if message[5] >= 16 && rights && c.descriptors.len() < 256 {
            let most = (size_of_val(&control) as u64 - 16) / 4;
            for k in 0..(control[0].saturating_sub(16) / 4).min(most) as usize {
                let fd = (control[2 + k / 2] >> (32 * (k % 2))) as u32;
                c.descriptors.push_back(fd.into());
            }
        }
        Some(())
    }

    fn receive(&mut self, i: usize) {
        if self.take_in(i).is_none() {
            return self.end_raw(i);
        }
        if let Some(c) = self.clients[i].as_mut()
            && let Some(raw) = c.raw
        {
            let samples = std::mem::take(&mut c.input);
            if let Some(id) = raw.playback {
                self.samples_of(i, id, &samples);
            }
            return;
        }
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let mut input = std::mem::take(&mut c.input);
        let mut at = 0;
        while let Some(header) = input.get(at..at + HEADER) {
            let word = |k: usize| {
                u32::from_be_bytes(header[k * 4..k * 4 + 4].try_into().expect("4 bytes"))
            };
            let (length, channel, flags) = (word(0) as usize, word(1), word(4));
            if length > MAX_PACKET {
                return self.drop_client(i);
            }
            let Some(payload) = input.get(at + HEADER..at + HEADER + length) else {
                break;
            };
            at += HEADER + length;
            match flags & SHM_MASK {
                0 if channel == INVALID => {
                    if self.command(i, payload).is_none() {
                        return self.drop_client(i);
                    }
                }
                0 => self.samples_of(i, channel, payload),
                f if f == SHM_DATA || f == SHM_DATA | SHM_MEMFD => {
                    let Some(c) = self.clients[i].as_mut() else {
                        return;
                    };
                    let Some(samples) = c.shared(flags, payload) else {
                        return self.drop_client(i);
                    };
                    let block = payload.first_chunk().map_or(0, |b| u32::from_be_bytes(*b));
                    // Copied: the client may use the block again.
                    c.packet(INVALID, block, SHM_RELEASE, &[]);
                    self.samples_of(i, channel, &samples);
                }
                // Releases and revocations of blocks: none of the server's are shared.
                _ => {}
            }
        }
        if let Some(c) = self.clients[i].as_mut() {
            input.drain(..at);
            c.input = input;
        }
    }

    /// Samples of a playback stream or of a sample being uploaded.
    fn samples_of(&mut self, i: usize, channel: u32, samples: &[u8]) {
        if let Some(p) = self
            .playbacks
            .get_mut(&channel)
            .filter(|p| p.client == Some(i))
        {
            let room = (MAX_LENGTH as usize).saturating_sub(p.queue.len());
            p.queue.extend(&samples[..samples.len().min(room)]);
            p.requested = p.requested.saturating_sub(samples.len() as u32);
            p.written += samples.len() as u64;
        } else if let Some(u) = self.uploads.get_mut(&channel).filter(|u| u.client == i) {
            let room = u.length.saturating_sub(u.sample.data.len());
            u.sample
                .data
                .extend_from_slice(&samples[..samples.len().min(room)]);
        }
    }

    /// A command of a client. `None`: not of the protocol, the connection ends.
    fn command(&mut self, i: usize, payload: &[u8]) -> Option<()> {
        let mut r = Reader(payload);
        let (command, tag) = (r.u32()?, r.u32()?);
        let mut reply = Writer::default();
        match self.answer(i, command, tag, &mut r, &mut reply) {
            // Answered later.
            Some(Ok(false)) => {}
            Some(Ok(true)) => self.clients[i].as_mut()?.control(REPLY, tag, &reply),
            Some(Err(code)) => {
                reply.0.clear();
                reply.u32(code);
                self.clients[i].as_mut()?.control(ERROR, tag, &reply);
            }
            None => return None,
        }
        Some(())
    }

    /// `Ok(true)`: `reply` answers it. `None`: the arguments are not those of the command.
    fn answer(
        &mut self,
        i: usize,
        command: u32,
        tag: u32,
        r: &mut Reader,
        reply: &mut Writer,
    ) -> Option<Result<bool, u32>> {
        const DONE: Option<Result<bool, u32>> = Some(Ok(true));
        let version = self.clients[i].as_ref()?.version;
        match command {
            AUTH => {
                let word = r.u32()?;
                let theirs = word & 0x0000_ffff;
                // Shared memory, and memfd with it, as the client offers them.
                let shm = word & OFFERS_SHM != 0 && theirs >= 13;
                let memfd = shm && word & OFFERS_MEMFD != 0 && theirs >= 31;
                r.arbitrary()?;
                self.clients[i].as_mut()?.version = theirs.min(VERSION);
                if theirs < 13 {
                    return Some(Err(NOT_SUPPORTED));
                }
                let shm = if shm { OFFERS_SHM } else { 0 };
                let memfd = if memfd { OFFERS_MEMFD } else { 0 };
                reply.u32(VERSION | shm | memfd);
            }
            SET_CLIENT_NAME => {
                self.clients[i].as_mut()?.proplist = r.proplist()?;
                reply.u32(i as u32);
            }
            SERVER_INFO => {
                reply
                    .string("pulseaudio")
                    .string("17.0")
                    .string("root")
                    .string("elfo");
                reply.sample_spec(5, self.mix.1, self.mix.0);
                reply.string(&self.sinks.get(&self.default_sink)?.name);
                match self.sources.get(&self.default_source) {
                    Some(s) => reply.string(&s.name),
                    None => reply.null(),
                };
                reply.u32(0);
                if version >= 15 {
                    reply.channel_map(&default_map(self.mix.1));
                }
            }
            LOOKUP_SINK | LOOKUP_SOURCE => {
                let name = r.string()??;
                let found = if command == LOOKUP_SINK {
                    self.find_sink(INVALID, Some(&name))
                } else {
                    self.find_source(INVALID, Some(&name))
                };
                let Some(index) = found else {
                    return Some(Err(NO_ENTITY));
                };
                reply.u32(index);
            }
            SINK_INFO => {
                let (index, name) = (r.u32()?, r.string()?);
                let Some(index) = self.find_sink(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                self.sink_info(reply, index, version);
            }
            SOURCE_INFO => {
                let (index, name) = (r.u32()?, r.string()?);
                let Some(index) = self.find_source(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                self.source_info(reply, index, version);
            }
            SINK_LIST => {
                for &index in self.sinks.keys() {
                    self.sink_info(reply, index, version);
                }
            }
            SOURCE_LIST => {
                for &index in self.sources.keys() {
                    self.source_info(reply, index, version);
                }
            }
            SINK_INPUT_INFO => {
                let id = r.u32()?;
                if self.is_loopback(id) {
                    self.loopback_stream(reply, id, false, version);
                } else if self.playbacks.contains_key(&id) {
                    self.sink_input(reply, id, version);
                } else {
                    return Some(Err(NO_ENTITY));
                }
            }
            SINK_INPUT_LIST => {
                for id in self.playbacks.keys().copied().collect::<Vec<_>>() {
                    self.sink_input(reply, id, version);
                }
                for id in self.loopbacks() {
                    self.loopback_stream(reply, id, false, version);
                }
            }
            SOURCE_OUTPUT_INFO => {
                let id = r.u32()?;
                if self.is_loopback(id) {
                    self.loopback_stream(reply, id, true, version);
                } else if self.records.contains_key(&id) {
                    self.source_output(reply, id, version);
                } else {
                    return Some(Err(NO_ENTITY));
                }
            }
            SOURCE_OUTPUT_LIST => {
                for id in self.records.keys().copied().collect::<Vec<_>>() {
                    self.source_output(reply, id, version);
                }
                for id in self.loopbacks() {
                    self.loopback_stream(reply, id, true, version);
                }
            }
            CLIENT_INFO => {
                let index = r.u32()? as usize;
                if self.clients.get(index).is_none_or(Option::is_none) {
                    return Some(Err(NO_ENTITY));
                }
                self.client_info(reply, index);
            }
            CLIENT_LIST => {
                for index in 0..self.clients.len() {
                    if self.clients[index].is_some() {
                        self.client_info(reply, index);
                    }
                }
            }
            MODULE_INFO => {
                let index = r.u32()?;
                if !self.modules.contains_key(&index) {
                    return Some(Err(NO_ENTITY));
                }
                self.module_info(reply, index, version);
            }
            MODULE_LIST => {
                for &index in self.modules.keys() {
                    self.module_info(reply, index, version);
                }
            }
            LOAD_MODULE => {
                let name = r.string()??;
                let arguments = r.string()?.unwrap_or_default();
                match self.load(&name, &arguments) {
                    Ok(index) => reply.u32(index),
                    Err(e) => return Some(Err(e)),
                };
            }
            UNLOAD_MODULE => {
                let index = r.u32()?;
                if !self.unload(index) {
                    return Some(Err(NO_ENTITY));
                }
            }
            SAMPLE_INFO => {
                let (index, name) = (r.u32()?, r.string()?);
                let Some(index) = self.find_sample(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                self.sample_info(reply, index, version);
            }
            SAMPLE_LIST => {
                for &index in self.samples.keys() {
                    self.sample_info(reply, index, version);
                }
            }
            CARD_LIST => {}
            CREATE_UPLOAD => {
                let name = r.string()??;
                let (format, channels, rate) = r.sample_spec()?;
                let map = r.channel_map()?;
                let length = r.u32()? as usize;
                let proplist = if version >= 13 {
                    r.proplist()?
                } else {
                    Vec::new()
                };
                let Some(layout) = Layout::new(format, channels, rate, &map) else {
                    return Some(Err(INVALID_ARGUMENT));
                };
                if length == 0
                    || length > SAMPLE_CACHE_MAX
                    || !length.is_multiple_of(layout.frame())
                {
                    return Some(Err(INVALID_ARGUMENT));
                }
                let channel = self.next;
                self.next += 1;
                let sample = Sample {
                    index: 0,
                    name,
                    layout,
                    proplist,
                    data: Vec::new(),
                };
                let upload = Upload {
                    client: i,
                    sample,
                    length,
                };
                self.uploads.insert(channel, upload);
                reply.u32(channel).u32(length as u32);
            }
            DELETE_UPLOAD => {
                let channel = r.u32()?;
                if self.uploads.remove(&channel).is_none() {
                    return Some(Err(NO_ENTITY));
                }
            }
            FINISH_UPLOAD => {
                let channel = r.u32()?;
                // Only the client that began an upload ends it, and with all that it announced.
                if !self
                    .uploads
                    .get(&channel)
                    .is_some_and(|u| u.client == i && u.sample.data.len() == u.length)
                {
                    return Some(Err(NO_ENTITY));
                }
                let upload = self.uploads.remove(&channel)?;
                let mut sample = upload.sample;
                // A sample of the same name is replaced and keeps its index.
                let (index, kind) = match self.find_sample(INVALID, Some(&sample.name)) {
                    Some(index) => (index, CHANGE),
                    None => {
                        self.next_sample += 1;
                        (self.next_sample - 1, NEW)
                    }
                };
                sample.index = index;
                self.samples.insert(index, sample);
                self.event(ON_SAMPLE, kind, index);
            }
            REMOVE_SAMPLE => {
                let name = r.string()??;
                let Some(index) = self.find_sample(INVALID, Some(&name)) else {
                    return Some(Err(NO_ENTITY));
                };
                self.samples.remove(&index);
                self.event(ON_SAMPLE, REMOVE, index);
            }
            PLAY_SAMPLE => {
                let (sink, sink_name) = (r.u32()?, r.string()?);
                let volume = r.u32()?;
                let name = r.string()??;
                let proplist = if version >= 13 {
                    r.proplist()?
                } else {
                    Vec::new()
                };
                let (Some(sink), Some(sample)) = (
                    self.find_sink(sink, sink_name.as_deref()),
                    self.find_sample(INVALID, Some(&name)),
                ) else {
                    return Some(Err(NO_ENTITY));
                };
                let Some(id) = self.play_sample(sample, sink, volume, proplist) else {
                    return Some(Err(INTERNAL));
                };
                if version >= 13 {
                    reply.u32(id);
                }
            }
            REGISTER_MEMFD => {
                let number = r.u32()?;
                let c = self.clients[i].as_mut()?;
                let fd = c.descriptors.pop_front()?;
                if let Some(old) = c.memory.insert(number, fd) {
                    files::close(old);
                }
                return Some(Ok(false));
            }
            KILL_CLIENT => {
                let index = r.u32()? as usize;
                if self.clients.get(index).is_none_or(Option::is_none) {
                    return Some(Err(NO_ENTITY));
                }
                if index == i {
                    return None;
                }
                self.drop_client(index);
            }
            MOVE_SINK_INPUT => {
                let (id, index, name) = (r.u32()?, r.u32()?, r.string()?);
                let Some(sink) = self.find_sink(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                if self.playbacks.contains_key(&id) {
                    self.move_playback(id, sink);
                } else if !self.move_loopback(id, false, sink) {
                    return Some(Err(NO_ENTITY));
                }
            }
            MOVE_SOURCE_OUTPUT => {
                let (id, index, name) = (r.u32()?, r.u32()?, r.string()?);
                let Some(source) = self.find_source(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                if self.records.contains_key(&id) {
                    self.move_record(id, source);
                } else if !self.move_loopback(id, true, source) {
                    return Some(Err(NO_ENTITY));
                }
            }
            SET_DEFAULT_SINK => {
                let name = r.string()??;
                let Some(index) = self.find_sink(INVALID, Some(&name)) else {
                    return Some(Err(NO_ENTITY));
                };
                self.default_sink = index;
                self.event(ON_SERVER, CHANGE, INVALID);
            }
            SET_DEFAULT_SOURCE => {
                let name = r.string()??;
                let Some(index) = self.find_source(INVALID, Some(&name)) else {
                    return Some(Err(NO_ENTITY));
                };
                self.default_source = index;
                self.event(ON_SERVER, CHANGE, INVALID);
            }
            STAT => {
                for _ in 0..5 {
                    reply.u32(0);
                }
            }
            SUBSCRIBE => self.clients[i].as_mut()?.subscribed = r.u32()?,
            CREATE_PLAYBACK => return self.create_playback(i, r, reply, version),
            CREATE_RECORD => return self.create_record(i, r, reply, version),
            DELETE_PLAYBACK | KILL_SINK_INPUT => {
                let id = r.u32()?;
                if command == KILL_SINK_INPUT && self.is_loopback(id) {
                    self.kill_loopback(id);
                    return DONE;
                }
                let Some(p) = self.playbacks.get(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                if command == KILL_SINK_INPUT {
                    self.tell(p.client, PLAYBACK_KILLED, id);
                }
                self.remove_playback(id);
            }
            DELETE_RECORD | KILL_SOURCE_OUTPUT => {
                let id = r.u32()?;
                if command == KILL_SOURCE_OUTPUT && self.is_loopback(id) {
                    self.kill_loopback(id);
                    return DONE;
                }
                let Some(record) = self.records.get(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                if command == KILL_SOURCE_OUTPUT {
                    self.tell(Some(record.client), RECORD_KILLED, id);
                }
                self.remove_record(id);
            }
            DRAIN => {
                let id = r.u32()?;
                let Some(p) = self.playbacks.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                p.drain = Some(tag);
                p.triggered = true;
                return Some(Ok(false));
            }
            CORK_PLAYBACK => {
                let (id, corked) = (r.u32()?, r.bool()?);
                let Some(p) = self.playbacks.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                p.corked = corked;
                host(if corked { STOP } else { START }, id, &[], &[]);
            }
            FLUSH_PLAYBACK => {
                let id = r.u32()?;
                let Some(p) = self.playbacks.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                p.queue.clear();
                p.read = p.written;
                if p.conv.is_some() {
                    let (sink, layout) = (p.sink, p.layout.clone());
                    let conv = self.conv_into(sink, &layout);
                    self.playbacks.get_mut(&id)?.conv = Some(conv);
                }
                let p = self.playbacks.get_mut(&id)?;
                p.padding = 0;
                p.playing = false;
                p.triggered = false;
                host(RESET, id, &[], &[]);
            }
            TRIGGER_PLAYBACK | PREBUF => {
                let id = r.u32()?;
                let Some(p) = self.playbacks.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                p.triggered = command == TRIGGER_PLAYBACK;
                if command == PREBUF {
                    p.playing = false;
                }
            }
            CORK_RECORD => {
                let (id, corked) = (r.u32()?, r.bool()?);
                let Some(record) = self.records.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                record.corked = corked;
                host(if corked { STOP } else { START }, id, &[], &[]);
            }
            FLUSH_RECORD => {
                let id = r.u32()?;
                let Some(record) = self.records.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                record.ready.clear();
            }
            PLAYBACK_LATENCY => {
                let id = r.u32()?;
                let (seconds, microseconds) = r.timeval()?;
                let Some(p) = self.playbacks.get(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                // Windows' own delay past the buffer is of the order of its period.
                reply.usec(p.layout.microseconds(u64::from(p.padding)) + 10_000);
                reply.usec(0).bool(p.playing && !p.corked);
                reply.timeval(seconds, microseconds);
                now(reply);
                reply.i64(p.written as i64).i64(p.read as i64);
                reply.u64(0).u64(p.read);
            }
            RECORD_LATENCY => {
                let id = r.u32()?;
                let (seconds, microseconds) = r.timeval()?;
                let Some(record) = self.records.get(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                reply.usec(0).usec(10_000).bool(!record.corked);
                reply.timeval(seconds, microseconds);
                now(reply);
                reply.i64(record.written as i64).i64(record.written as i64);
            }
            SET_PLAYBACK_ATTR => {
                let id = r.u32()?;
                let (max, target, prebuffer, minimum) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                let Some(p) = self.playbacks.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                p.set_attributes(max, target, prebuffer, minimum);
                reply
                    .u32(MAX_LENGTH)
                    .u32(p.target)
                    .u32(p.prebuffer)
                    .u32(p.minimum);
                if version >= 13 {
                    reply.usec(p.layout.microseconds(u64::from(p.buffer)));
                }
            }
            SET_RECORD_ATTR => {
                let id = r.u32()?;
                let (_, fragment) = (r.u32()?, r.u32()?);
                let Some(record) = self.records.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                record.fragment = fragment_of(&record.layout, fragment);
                reply.u32(MAX_LENGTH).u32(record.fragment);
                if version >= 13 {
                    reply.usec(10_000);
                }
            }
            PLAYBACK_RATE | RECORD_RATE => {
                let (id, rate) = (r.u32()?, r.u32()?);
                if rate == 0 || rate > 768_000 {
                    return Some(Err(INVALID_ARGUMENT));
                }
                if command == PLAYBACK_RATE {
                    let Some(p) = self.playbacks.get_mut(&id) else {
                        return Some(Err(NO_ENTITY));
                    };
                    p.layout.rate = rate;
                    let sink = p.sink;
                    self.move_playback(id, sink);
                } else {
                    let Some(record) = self.records.get_mut(&id) else {
                        return Some(Err(NO_ENTITY));
                    };
                    record.layout.rate = rate;
                    let source = record.source;
                    self.move_record(id, source);
                }
            }
            SET_PLAYBACK_NAME | SET_RECORD_NAME => {
                let id = r.u32()?;
                let name = r.string()??;
                let list = if command == SET_PLAYBACK_NAME {
                    self.playbacks.get_mut(&id).map(|p| &mut p.proplist)
                } else {
                    self.records.get_mut(&id).map(|p| &mut p.proplist)
                };
                let Some(list) = list else {
                    return Some(Err(NO_ENTITY));
                };
                merge(list, vec![("media.name".to_string(), name.into_bytes())]);
            }
            PLAYBACK_PROPLIST | RECORD_PROPLIST => {
                let id = r.u32()?;
                r.u32()?;
                let new = r.proplist()?;
                let list = if command == PLAYBACK_PROPLIST {
                    self.playbacks.get_mut(&id).map(|p| &mut p.proplist)
                } else {
                    self.records.get_mut(&id).map(|p| &mut p.proplist)
                };
                merge(list?, new);
            }
            CLIENT_PROPLIST => {
                r.u32()?;
                let new = r.proplist()?;
                merge(&mut self.clients[i].as_mut()?.proplist, new);
            }
            SET_SINK_VOLUME | SET_SINK_MUTE => {
                let (index, name) = (r.u32()?, r.string()?);
                let Some(index) = self.find_sink(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                let s = self.sinks.get_mut(&index)?;
                if command == SET_SINK_VOLUME {
                    s.volume = r.cvolume()?;
                } else {
                    s.muted = r.bool()?;
                }
                self.event(ON_SINK, CHANGE, index);
            }
            SET_SOURCE_VOLUME | SET_SOURCE_MUTE => {
                let (index, name) = (r.u32()?, r.string()?);
                let Some(index) = self.find_source(index, name.as_deref()) else {
                    return Some(Err(NO_ENTITY));
                };
                let s = self.sources.get_mut(&index)?;
                if command == SET_SOURCE_VOLUME {
                    s.volume = r.cvolume()?;
                } else {
                    s.muted = r.bool()?;
                }
                self.event(ON_SOURCE, CHANGE, index);
            }
            SET_SINK_INPUT_VOLUME | SET_SINK_INPUT_MUTE => {
                let id = r.u32()?;
                if self.is_loopback(id) {
                    if command == SET_SINK_INPUT_VOLUME {
                        let volume = r.cvolume()?;
                        self.set_loopback(id, false, Some(volume), None);
                    } else {
                        let muted = r.bool()?;
                        self.set_loopback(id, false, None, Some(muted));
                    }
                    self.event(ON_SINK_INPUT, CHANGE, id);
                    return DONE;
                }
                let Some(p) = self.playbacks.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                if command == SET_SINK_INPUT_VOLUME {
                    p.volume = r.cvolume()?;
                } else {
                    p.muted = r.bool()?;
                }
                self.event(ON_SINK_INPUT, CHANGE, id);
            }
            SET_SOURCE_OUTPUT_VOLUME | SET_SOURCE_OUTPUT_MUTE => {
                let id = r.u32()?;
                if self.is_loopback(id) {
                    if command == SET_SOURCE_OUTPUT_VOLUME {
                        let volume = r.cvolume()?;
                        self.set_loopback(id, true, Some(volume), None);
                    } else {
                        let muted = r.bool()?;
                        self.set_loopback(id, true, None, Some(muted));
                    }
                    self.event(ON_SOURCE_OUTPUT, CHANGE, id);
                    return DONE;
                }
                let Some(record) = self.records.get_mut(&id) else {
                    return Some(Err(NO_ENTITY));
                };
                if command == SET_SOURCE_OUTPUT_VOLUME {
                    record.volume = r.cvolume()?;
                } else {
                    record.muted = r.bool()?;
                }
                self.event(ON_SOURCE_OUTPUT, CHANGE, id);
            }
            // Windows suspends its devices by itself.
            SUSPEND_SINK | SUSPEND_SOURCE | EXIT | REMOVE_CLIENT_PROPLIST => {}
            _ => return Some(Err(NOT_SUPPORTED)),
        }
        DONE
    }

    fn create_playback(
        &mut self,
        i: usize,
        r: &mut Reader,
        reply: &mut Writer,
        version: u32,
    ) -> Option<Result<bool, u32>> {
        let (format, channels, rate) = r.sample_spec()?;
        let map = r.channel_map()?;
        let (sink, sink_name) = (r.u32()?, r.string()?);
        let max = r.u32()?;
        let corked = r.bool()?;
        let (target, prebuffer, minimum) = (r.u32()?, r.u32()?, r.u32()?);
        r.u32()?;
        let volume = r.cvolume()?;
        for _ in 0..7 {
            r.bool()?;
        }
        let muted = r.bool()?;
        r.bool()?;
        let proplist = r.proplist()?;
        let mut volume_set = true;
        if version >= 14 {
            volume_set = r.bool()?;
            r.bool()?;
        }
        if version >= 15 {
            for _ in 0..3 {
                r.bool()?;
            }
        }
        if version >= 17 {
            r.bool()?;
        }
        if version >= 18 {
            r.bool()?;
        }
        if version >= 21 {
            for _ in 0..r.u8()? {
                r.format_info()?;
            }
        }
        let Some(layout) = Layout::new(format, channels, rate, &map) else {
            return Some(Err(INVALID_ARGUMENT));
        };
        let Some(sink) = self.find_sink(sink, sink_name.as_deref()) else {
            return Some(Err(NO_ENTITY));
        };
        let id = self.next;
        self.next += 1;
        let mut p = Playback {
            client: Some(i),
            sink,
            conv: None,
            tap: None,
            volume: if volume_set && !volume.is_empty() {
                volume
            } else {
                vec![NORMAL; layout.channels()]
            },
            layout,
            proplist,
            muted,
            corked,
            queue: VecDeque::new(),
            requested: 0,
            target: 0,
            prebuffer: 0,
            minimum: 0,
            buffer: 0,
            padding: 0,
            playing: false,
            triggered: false,
            drain: None,
            written: 0,
            read: 0,
        };
        p.set_attributes(max, target, prebuffer, minimum);
        if !self.attach(id, &mut p) {
            return Some(Err(INTERNAL));
        }
        p.requested = p.target;
        reply.u32(id).u32(id).u32(p.target);
        reply
            .u32(MAX_LENGTH)
            .u32(p.target)
            .u32(p.prebuffer)
            .u32(p.minimum);
        reply.sample_spec(p.layout.format, p.layout.channels() as u8, p.layout.rate);
        reply.channel_map(&p.layout.map);
        reply
            .u32(sink)
            .string(&self.sinks.get(&sink)?.name)
            .bool(false);
        if version >= 13 {
            reply.usec(p.layout.microseconds(u64::from(p.buffer)));
        }
        if version >= 21 {
            reply.pcm_format();
        }
        self.playbacks.insert(id, p);
        self.event(ON_SINK_INPUT, NEW, id);
        Some(Ok(true))
    }

    fn create_record(
        &mut self,
        i: usize,
        r: &mut Reader,
        reply: &mut Writer,
        version: u32,
    ) -> Option<Result<bool, u32>> {
        let (format, channels, rate) = r.sample_spec()?;
        let map = r.channel_map()?;
        let (source, source_name) = (r.u32()?, r.string()?);
        r.u32()?;
        let corked = r.bool()?;
        let fragment = r.u32()?;
        for _ in 0..7 {
            r.bool()?;
        }
        let peaks = r.bool()?;
        r.bool()?;
        let proplist = r.proplist()?;
        let direct = r.u32()?;
        if version >= 14 {
            r.bool()?;
        }
        if version >= 15 {
            r.bool()?;
            r.bool()?;
        }
        let (mut volume, mut muted) = (Vec::new(), false);
        if version >= 22 {
            for _ in 0..r.u8()? {
                r.format_info()?;
            }
            volume = r.cvolume()?;
            muted = r.bool()?;
            for _ in 0..4 {
                r.bool()?;
            }
        }
        let Some(layout) = Layout::new(format, channels, rate, &map) else {
            return Some(Err(INVALID_ARGUMENT));
        };
        // A monitor of one stream is a record of the monitor of its sink.
        let direct = (direct != INVALID).then_some(direct);
        let monitored = match direct {
            Some(id) => {
                let sink = self.playbacks.get(&id).map(|p| p.sink);
                let Some(sink) = sink.and_then(|s| self.sinks.get(&s)) else {
                    return Some(Err(NO_ENTITY));
                };
                Some(sink.monitor)
            }
            None => None,
        };
        let found = monitored.or_else(|| self.find_source(source, source_name.as_deref()));
        let Some(source) = found else {
            // The microphone is only for containers that were given it.
            return Some(Err(if self.access == Access::Record {
                NO_ENTITY
            } else {
                ACCESS
            }));
        };
        let id = self.next;
        self.next += 1;
        let mut record = Record {
            client: i,
            source,
            conv: None,
            direct,
            peaks,
            volume: if volume.is_empty() {
                vec![NORMAL; layout.channels()]
            } else {
                volume
            },
            fragment: fragment_of(&layout, fragment),
            layout,
            proplist,
            muted,
            corked,
            ready: Vec::new(),
            written: 0,
        };
        if !self.listen_to(id, &mut record) {
            return Some(Err(INTERNAL));
        }
        reply.u32(id).u32(id).u32(MAX_LENGTH).u32(record.fragment);
        let layout = &record.layout;
        reply.sample_spec(layout.format, layout.channels() as u8, layout.rate);
        reply.channel_map(&layout.map);
        reply
            .u32(source)
            .string(&self.sources.get(&source)?.name)
            .bool(false);
        if version >= 13 {
            reply.usec(10_000);
        }
        if version >= 22 {
            reply.pcm_format();
        }
        self.records.insert(id, record);
        self.event(ON_SOURCE_OUTPUT, NEW, id);
        Some(Ok(true))
    }

    /// Connects a playback stream to its sink: a stream of Windows, or the mix.
    fn attach(&mut self, id: u32, p: &mut Playback) -> bool {
        (p.conv, p.tap, p.padding) = (None, None, 0);
        if p.sink != HARDWARE {
            p.conv = Some(self.conv_into(p.sink, &p.layout));
            p.buffer = p.target / p.layout.frame() as u32;
            return true;
        }
        if self.access != Access::Record {
            p.tap = Some(self.conv_into(HARDWARE, &p.layout));
        }
        // The buffer of Windows holds the target, within what it mixes well.
        let frames = p.target / p.layout.frame() as u32;
        let frames = frames.clamp(p.layout.rate / 25, p.layout.rate / 2);
        match open_stream(id, &p.layout, false, frames) {
            Some(buffer) => {
                p.buffer = buffer;
                true
            }
            None => false,
        }
    }

    /// Connects a recording stream to its source.
    fn listen_to(&mut self, id: u32, record: &mut Record) -> bool {
        record.conv = None;
        record.ready.clear();
        let peaked = |conv: Conv| if record.peaks { conv.peaks() } else { conv };
        if let Some(p) = record.direct.and_then(|id| self.playbacks.get(&id)) {
            let l = &p.layout;
            let conv = Conv::new(&l.map, l.rate, &record.layout.map, record.layout.rate);
            record.conv = Some(peaked(conv));
            return true;
        }
        if record.source != HARDWARE {
            record.conv = Some(peaked(self.conv_from(record.source, &record.layout)));
            return true;
        }
        if record.peaks {
            // Windows does not keep peaks: the microphone is read as it is and reduced here.
            let mix = self.windows();
            let conv = Conv::new(&mix.map, mix.rate, &record.layout.map, record.layout.rate);
            record.conv = Some(conv.peaks());
            return open_stream(id, &mix, true, mix.rate / 2).is_some();
        }
        // Half a second may wait between two reads.
        let rate = record.layout.rate;
        let opened = open_stream(id, &record.layout, true, rate / 2).is_some();
        if opened && record.corked {
            host(STOP, id, &[], &[]);
        }
        opened
    }

    fn move_playback(&mut self, id: u32, sink: u32) {
        let Some(mut p) = self.playbacks.remove(&id) else {
            return;
        };
        if p.sink == HARDWARE {
            host(CLOSE, id, &[], &[]);
        }
        p.sink = sink;
        self.kill_direct(id);
        if self.attach(id, &mut p) {
            self.tell_moved(id, &p);
            self.playbacks.insert(id, p);
            self.event(ON_SINK_INPUT, CHANGE, id);
        } else {
            self.tell(p.client, PLAYBACK_KILLED, id);
            self.event(ON_SINK_INPUT, REMOVE, id);
        }
    }

    fn move_record(&mut self, id: u32, source: u32) {
        let Some(mut record) = self.records.remove(&id) else {
            return;
        };
        if record.source == HARDWARE {
            host(CLOSE, id, &[], &[]);
        }
        record.source = source;
        record.direct = None;
        if self.listen_to(id, &mut record) {
            self.tell_record_moved(id, &record);
            self.records.insert(id, record);
            self.event(ON_SOURCE_OUTPUT, CHANGE, id);
        } else {
            self.tell(Some(record.client), RECORD_KILLED, id);
            self.event(ON_SOURCE_OUTPUT, REMOVE, id);
        }
    }

    /// `PLAYBACK_STREAM_MOVED`: the new sink and the buffer the stream has there.
    fn tell_moved(&mut self, id: u32, p: &Playback) {
        let Some(name) = self.sinks.get(&p.sink).map(|s| s.name.clone()) else {
            return;
        };
        let Some(c) = p.client.and_then(|i| self.clients[i].as_mut()) else {
            return;
        };
        let mut w = Writer::default();
        w.u32(id).u32(p.sink).string(&name).bool(false);
        if c.version >= 13 {
            w.u32(MAX_LENGTH)
                .u32(p.target)
                .u32(p.prebuffer)
                .u32(p.minimum);
            w.usec(p.layout.microseconds(u64::from(p.buffer)));
        }
        c.control(PLAYBACK_STREAM_MOVED, INVALID, &w);
    }

    fn tell_record_moved(&mut self, id: u32, record: &Record) {
        let Some(name) = self.sources.get(&record.source).map(|s| s.name.clone()) else {
            return;
        };
        let Some(c) = self.clients[record.client].as_mut() else {
            return;
        };
        let mut w = Writer::default();
        w.u32(id).u32(record.source).string(&name).bool(false);
        if c.version >= 13 {
            w.u32(MAX_LENGTH).u32(record.fragment).usec(10_000);
        }
        c.control(RECORD_STREAM_MOVED, INVALID, &w);
    }

    /// Tells a client about one of its streams.
    fn tell(&mut self, client: Option<usize>, command: u32, id: u32) {
        if let Some(c) = client.and_then(|i| self.clients[i].as_mut()) {
            let mut w = Writer::default();
            w.u32(id);
            c.control(command, INVALID, &w);
        }
    }

    fn find_sample(&self, index: u32, name: Option<&str>) -> Option<u32> {
        match name {
            Some(name) => self
                .samples
                .values()
                .find(|s| s.name == name)
                .map(|s| s.index),
            None => self.samples.contains_key(&index).then_some(index),
        }
    }

    /// Plays a sample of the cache as a stream of its own; its index.
    fn play_sample(
        &mut self,
        sample: u32,
        sink: u32,
        volume: u32,
        proplist: Proplist,
    ) -> Option<u32> {
        let id = self.next;
        self.next += 1;
        let s = self.samples.get(&sample)?;
        let mut list = s.proplist.clone();
        let name = s.name.clone().into_bytes();
        merge(&mut list, vec![("media.name".into(), name)]);
        merge(&mut list, proplist);
        let volume = if volume == INVALID { NORMAL } else { volume };
        let mut p = Playback {
            client: None,
            sink,
            conv: None,
            tap: None,
            volume: vec![volume; s.layout.channels()],
            layout: s.layout.clone(),
            proplist: list,
            muted: false,
            corked: false,
            queue: s.data.iter().copied().collect(),
            requested: 0,
            target: 0,
            prebuffer: 0,
            minimum: 0,
            buffer: 0,
            padding: 0,
            playing: false,
            triggered: true,
            drain: None,
            written: s.data.len() as u64,
            read: 0,
        };
        p.set_attributes(0, INVALID, 0, INVALID);
        if !self.attach(id, &mut p) {
            return None;
        }
        self.playbacks.insert(id, p);
        self.event(ON_SINK_INPUT, NEW, id);
        Some(id)
    }

    /// Moves what waits in the streams of the hardware to Windows, starts and ends streams, and
    /// asks the clients for more.
    fn play(&mut self) {
        let hardware = self.sinks.get(&HARDWARE);
        let (volume, muted) = hardware.map_or((Vec::new(), false), |s| (s.volume.clone(), s.muted));
        let monitoring = self.monitoring();
        let mut finished = Vec::new();
        for (&id, p) in &mut self.playbacks {
            let mut client = p.client.and_then(|i| self.clients[i].as_mut());
            let frame = p.layout.frame();
            if !p.corked {
                if !p.playing
                    && p.queue.len() >= frame
                    && (p.triggered || p.queue.len() >= p.prebuffer as usize)
                {
                    p.playing = true;
                    if let Some(client) = &mut client {
                        let mut w = Writer::default();
                        w.u32(id);
                        client.control(STARTED, INVALID, &w);
                    }
                }
                if p.playing && p.conv.is_none() {
                    let room = (p.target / frame as u32)
                        .min(p.buffer)
                        .saturating_sub(p.padding);
                    let n = (p.queue.len() / frame).min(room as usize) * frame;
                    let gains = p.layout.gains(&p.volume, &volume, p.muted || muted);
                    let guest: Vec<u8> = p.queue.range(..n).copied().collect();
                    let samples = p.layout.to_windows(&guest, &gains);
                    if let Some(reply) = host(WRITE, id, &[], &samples) {
                        let taken = le(&reply, 0) as usize * frame;
                        if let Some(tap) = p.tap.as_mut().filter(|_| monitoring) {
                            tap.push(&p.layout.floats(&guest[..taken], &gains));
                            tap.limit(self.mix.0 as usize);
                        }
                        if self.records.values().any(|r| r.direct == Some(id)) {
                            let own = p.layout.gains(&p.volume, &[], p.muted);
                            let floats = p.layout.floats(&guest[..taken], &own);
                            direct(&mut self.records, &mut self.clients, id, &floats);
                            client = p.client.and_then(|i| self.clients[i].as_mut());
                        }
                        p.queue.drain(..taken);
                        p.read += taken as u64;
                        p.padding = le(&reply, 4);
                    }
                }
            }
            if p.queue.len() < frame && p.padding == 0 {
                match &mut client {
                    Some(client) => {
                        if let Some(tag) = p.drain.take() {
                            client.control(REPLY, tag, &Writer::default());
                            p.playing = false;
                            p.triggered = false;
                        } else if p.playing {
                            p.playing = false;
                            p.triggered = false;
                            let mut w = Writer::default();
                            w.u32(id).i64(p.read as i64);
                            client.control(UNDERFLOW, INVALID, &w);
                        }
                    }
                    None => finished.push(id),
                }
            }
            let missing = p.target.saturating_sub(p.waiting() + p.requested);
            if let Some(client) = client
                && missing >= p.minimum
            {
                let mut w = Writer::default();
                w.u32(id).u32(missing);
                client.control(REQUEST, INVALID, &w);
                p.requested += missing;
            }
        }
        for id in finished {
            self.remove_playback(id);
        }
    }

    /// Sends what the microphone recorded.
    fn record(&mut self) {
        let microphone = self.sources.get(&HARDWARE);
        let (volume, muted) =
            microphone.map_or((Vec::new(), false), |s| (s.volume.clone(), s.muted));
        for (&id, r) in &mut self.records {
            let Some(client) = self.clients[r.client].as_mut() else {
                continue;
            };
            if r.corked || r.source != HARDWARE {
                continue;
            }
            let Some(samples) = host(READ, id, &[], &[]) else {
                continue;
            };
            if r.conv.is_some() {
                // Peaks: the samples are at the rate and channels of the mix.
                let gains = volume
                    .first()
                    .map_or(1.0, |&v| (v as f32 / NORMAL as f32).powi(3));
                let gain = if muted { 0.0 } else { gains };
                let floats: Vec<f32> = samples
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b) * gain)
                    .collect();
                r.take(&floats);
            } else {
                let gains = r.layout.gains(&r.volume, &volume, r.muted || muted);
                r.layout.to_guest(&samples, &gains, &mut r.ready);
            }
            r.send(id, client);
        }
    }

    fn sink_input(&self, w: &mut Writer, id: u32, version: u32) {
        let Some(p) = self.playbacks.get(&id) else {
            return;
        };
        w.u32(id).string(&media_name(&p.proplist)).u32(INVALID);
        w.u32(p.client.map_or(INVALID, |c| c as u32)).u32(p.sink);
        w.sample_spec(p.layout.format, p.layout.channels() as u8, p.layout.rate);
        w.channel_map(&p.layout.map).cvolume(&p.volume);
        w.usec(p.layout.microseconds(u64::from(p.padding)))
            .usec(10_000);
        w.string("Windows").string("elfo").bool(p.muted);
        if version >= 13 {
            w.proplist(&p.proplist);
        }
        if version >= 19 {
            w.bool(p.corked);
        }
        if version >= 20 {
            w.bool(true).bool(true);
        }
        if version >= 21 {
            w.pcm_format();
        }
    }

    fn source_output(&self, w: &mut Writer, id: u32, version: u32) {
        let Some(r) = self.records.get(&id) else {
            return;
        };
        w.u32(id).string(&media_name(&r.proplist)).u32(INVALID);
        w.u32(r.client as u32).u32(r.source);
        w.sample_spec(r.layout.format, r.layout.channels() as u8, r.layout.rate);
        w.channel_map(&r.layout.map);
        w.usec(0).usec(10_000).string("Windows").string("elfo");
        if version >= 13 {
            w.proplist(&r.proplist);
        }
        if version >= 19 {
            w.bool(r.corked);
        }
        if version >= 22 {
            w.cvolume(&r.volume).bool(r.muted).bool(true).bool(true);
            w.pcm_format();
        }
    }

    fn client_info(&self, w: &mut Writer, index: usize) {
        let Some(c) = &self.clients[index] else {
            return;
        };
        let name = property(&c.proplist, "application.name");
        w.u32(index as u32)
            .string(&name)
            .u32(INVALID)
            .string("protocol-native.c");
        w.proplist(&c.proplist);
    }

    /// A sample of the cache, as `pa_sample_info` has it.
    fn sample_info(&self, w: &mut Writer, index: u32, version: u32) {
        let Some(s) = self.samples.get(&index) else {
            return;
        };
        let l = &s.layout;
        w.u32(index).string(&s.name);
        w.cvolume(&vec![NORMAL; l.channels()]);
        w.usec(l.microseconds((s.data.len() / l.frame()) as u64));
        w.sample_spec(l.format, l.channels() as u8, l.rate);
        w.channel_map(&l.map);
        // Not loaded on demand from a file.
        w.u32(s.data.len() as u32).bool(false).null();
        if version >= 13 {
            w.proplist(&s.proplist);
        }
    }
}

/// Opens the stream on the Windows side; the frames of its buffer.
fn open_stream(id: u32, layout: &Layout, capture: bool, frames: u32) -> Option<u32> {
    let words = [
        u32::from(capture) * CAPTURE,
        layout.rate,
        layout.channels() as u32,
        layout.mask,
        frames,
    ];
    host(OPEN, id, &words, &[]).map(|r| le(&r, 0))
}

/// Bytes of the packets of a recording: what the client asked, within 5 ms and half a second.
fn fragment_of(layout: &Layout, asked: u32) -> u32 {
    let frame = layout.frame() as u32;
    let asked = if asked == INVALID {
        layout.bytes(20)
    } else {
        asked.clamp(layout.bytes(5), layout.bytes(500))
    };
    (asked - asked % frame).max(frame)
}

fn now(w: &mut Writer) {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    w.timeval(t.as_secs() as u32, t.subsec_micros());
}

fn merge(list: &mut Proplist, new: Proplist) {
    for (key, value) in new {
        list.retain(|(k, _)| *k != key);
        list.push((key, value));
    }
}

fn property(list: &Proplist, key: &str) -> String {
    list.iter()
        .find(|(k, _)| k == key)
        .map_or_else(String::new, |(_, v)| {
            String::from_utf8_lossy(v).into_owned()
        })
}

fn media_name(list: &Proplist) -> String {
    property(list, "media.name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_reach_windows_in_the_order_of_its_speakers() {
        // ALSA's 5.1: the centre and the LFE come after the rear ones.
        let l = Layout::new(3, 6, 48_000, &[1, 2, 5, 6, 3, 7]).expect("valid");
        assert_eq!(l.mask, 0x3f);
        assert_eq!(l.order, [0, 1, 4, 5, 2, 3]);
        let guest: Vec<u8> = (1i16..=6).flat_map(|v| (v * 100).to_le_bytes()).collect();
        let windows = l.to_windows(&guest, &[1.0; 6]);
        let mut back = Vec::new();
        l.to_guest(&windows, &[1.0; 6], &mut back);
        assert_eq!(back, guest);
    }

    #[test]
    fn a_volume_of_half_is_an_eighth_of_the_amplitude() {
        let l = Layout::new(3, 2, 48_000, &[]).expect("valid");
        assert_eq!(l.map, [1, 2]);
        assert_eq!(
            l.gains(&[NORMAL / 2], &[NORMAL, NORMAL], false),
            [0.125, 0.125]
        );
        assert_eq!(l.gains(&[NORMAL], &[NORMAL], true), [0.0, 0.0]);
    }
}
