//! The server of PulseAudio's native protocol, as `libpulse` speaks it (version 32, without
//! shared memory: samples travel on the socket). One sink, the default output of Windows, and
//! for containers that may record, one source, its default input.

use super::wire::{INVALID, Reader, Writer};
use super::*;
use crate::files;
use crate::files::ops::AT_FDCWD;
use crate::sys::{network, wait};
use std::collections::{HashMap, VecDeque};

const EAGAIN: i64 = 11;
const AF_UNIX: u64 = 1;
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
/// Index of the one sink and of the one source.
const DEVICE: u32 = 0;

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
const SERVER_INFO: u32 = 20;
const SINK_INFO: u32 = 21;
const SINK_LIST: u32 = 22;
const SOURCE_INFO: u32 = 23;
const SOURCE_LIST: u32 = 24;
const MODULE_LIST: u32 = 26;
const CLIENT_INFO: u32 = 27;
const CLIENT_LIST: u32 = 28;
const SINK_INPUT_INFO: u32 = 29;
const SINK_INPUT_LIST: u32 = 30;
const SOURCE_OUTPUT_INFO: u32 = 31;
const SOURCE_OUTPUT_LIST: u32 = 32;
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
const KILL_SINK_INPUT: u32 = 49;
const RECORD_LATENCY: u32 = 57;
const CORK_RECORD: u32 = 58;
const FLUSH_RECORD: u32 = 59;
const PREBUF: u32 = 60;
const REQUEST: u32 = 61;
const UNDERFLOW: u32 = 63;
const SUBSCRIBE_EVENT: u32 = 66;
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
const REMOVE_CLIENT_PROPLIST: u32 = 85;
const STARTED: u32 = 86;
const CARD_LIST: u32 = 89;
const SET_SOURCE_OUTPUT_VOLUME: u32 = 98;
const SET_SOURCE_OUTPUT_MUTE: u32 = 99;

// Errors of the protocol.
const ACCESS: u32 = 1;
const INVALID_ARGUMENT: u32 = 3;
const NO_ENTITY: u32 = 5;
const INTERNAL: u32 = 10;
const NOT_SUPPORTED: u32 = 19;

// Facilities and types of a subscription event.
const ON_SINK: u32 = 0;
const ON_SOURCE: u32 = 1;
const ON_SINK_INPUT: u32 = 2;
const ON_SOURCE_OUTPUT: u32 = 3;
const NEW: u32 = 0;
const CHANGE: u32 = 0x10;
const REMOVE: u32 = 0x20;

type Proplist = Vec<(String, Vec<u8>)>;

/// A request to the Windows side; what follows the 1 of success.
fn host(op: u8, id: u32, words: &[u32], samples: &[u8]) -> Option<Vec<u8>> {
    let mut m = vec![op];
    for v in std::iter::once(&id).chain(words) {
        m.extend_from_slice(&v.to_le_bytes());
    }
    m.extend_from_slice(samples);
    let mut reply = crate::hostfs::audio(&m).ok()?;
    (reply.first() == Some(&1)).then(|| reply.split_off(1))
}

fn le(bytes: &[u8], at: usize) -> u32 {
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
fn default_map(channels: u8) -> Vec<u8> {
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
struct Layout {
    format: u8,
    rate: u32,
    map: Vec<u8>,
    mask: u32,
    /// The channel of the guest at each place of the frame of Windows.
    order: Vec<usize>,
}

impl Layout {
    fn new(format: u8, channels: u8, rate: u32, map: &[u8]) -> Option<Layout> {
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

    /// Frames of the guest as floats in the order of Windows.
    fn to_windows(&self, guest: &[u8], gains: &[f32]) -> Vec<u8> {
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
    fn to_guest(&self, windows: &[u8], gains: &[f32], out: &mut Vec<u8>) {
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
    client: usize,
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

struct Client {
    fd: u64,
    input: Vec<u8>,
    output: Vec<u8>,
    version: u32,
    proplist: Proplist,
    /// Facilities whose events it asked for.
    subscribed: u32,
}

impl Client {
    fn send(&mut self, channel: u32, payload: &[u8]) {
        self.output
            .extend_from_slice(&(payload.len() as u32).to_be_bytes());
        self.output.extend_from_slice(&channel.to_be_bytes());
        self.output.extend_from_slice(&[0; 12]);
        self.output.extend_from_slice(payload);
    }

    /// A packet of the control channel: command, tag of the request, arguments.
    fn control(&mut self, command: u32, tag: u32, arguments: &Writer) {
        let mut w = Writer::default();
        w.u32(command).u32(tag);
        w.0.extend_from_slice(&arguments.0);
        self.send(INVALID, &w.0);
    }
}

struct Server {
    access: Access,
    /// Rate and channels Windows mixes at.
    mix: (u32, u8),
    clients: Vec<Option<Client>>,
    playbacks: HashMap<u32, Playback>,
    records: HashMap<u32, Record>,
    next: u32,
    sink_volume: Vec<u32>,
    sink_muted: bool,
    source_volume: Vec<u32>,
    source_muted: bool,
}

fn listen(path: &str) -> Result<u64, i64> {
    let mut address = (AF_UNIX as u16).to_le_bytes().to_vec();
    address.extend_from_slice(path.as_bytes());
    address.push(0);
    for (at, _) in path.match_indices('/').skip(1) {
        let _ = files::ops::mkdir(AT_FDCWD, &path[..at], 0o755);
    }
    let _ = files::ops::remove(AT_FDCWD, path, false);
    let fd = network::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    let fd = u64::try_from(fd).map_err(|_| fd)?;
    let mut r = network::bind(fd, address.as_ptr() as u64, address.len() as u64);
    if r == 0 {
        // Programs of any user of the container may connect.
        crate::sys::chmod_at(AT_FDCWD, address[2..].as_ptr() as u64, 0o777);
        r = network::listen(fd, 32);
    }
    if r != 0 {
        files::close(fd);
        return Err(r);
    }
    Ok(fd)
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
        sink_volume: vec![NORMAL; usize::from(mix.1)],
        sink_muted: false,
        source_volume: vec![NORMAL; usize::from(mix.1)],
        source_muted: false,
    };
    let entry = |fd: u64, events: u16| {
        let mut p = [0u8; 8];
        p[..4].copy_from_slice(&(fd as i32).to_le_bytes());
        p[4..6].copy_from_slice(&events.to_le_bytes());
        p
    };
    loop {
        let mut polls: Vec<[u8; 8]> = listeners.iter().map(|&fd| entry(fd, POLLIN)).collect();
        let mut owners = Vec::new();
        for (i, c) in server.clients.iter().enumerate() {
            if let Some(c) = c {
                let writing = if c.output.is_empty() { 0 } else { POLLOUT };
                polls.push(entry(c.fd, POLLIN | writing));
                owners.push(i);
            }
        }
        wait::poll(polls.as_mut_ptr() as u64, polls.len() as u64, server.wait());
        let ready = |i: usize| u16::from_le_bytes([polls[i][6], polls[i][7]]);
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
        server.record();
        for i in 0..server.clients.len() {
            server.flush(i);
        }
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
        playing.chain(recording).min().unwrap_or(u64::MAX)
    }

    fn accept(&mut self, listener: u64) {
        let fd = network::accept(listener, 0, 0, SOCK_NONBLOCK | SOCK_CLOEXEC);
        let Ok(fd) = u64::try_from(fd) else {
            return;
        };
        let client = Client {
            fd,
            input: Vec::new(),
            output: Vec::new(),
            version: VERSION,
            proplist: Vec::new(),
            subscribed: 0,
        };
        match self.clients.iter().position(Option::is_none) {
            Some(i) => self.clients[i] = Some(client),
            None => self.clients.push(Some(client)),
        }
    }

    fn drop_client(&mut self, i: usize) {
        if let Some(c) = self.clients[i].take() {
            files::close(c.fd);
        }
        let playbacks: Vec<u32> = self
            .playbacks
            .iter()
            .filter(|(_, p)| p.client == i)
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

    fn receive(&mut self, i: usize) {
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        let mut chunk = vec![0u8; 65536];
        let n = files::read(c.fd, &mut chunk);
        if n == -EAGAIN {
            return;
        }
        if n <= 0 {
            return self.drop_client(i);
        }
        c.input.extend_from_slice(&chunk[..n as usize]);
        let mut input = std::mem::take(&mut c.input);
        let mut at = 0;
        while let Some(header) = input.get(at..at + HEADER) {
            let word = |k: usize| {
                u32::from_be_bytes(header[k * 4..k * 4 + 4].try_into().expect("4 bytes"))
            };
            let (length, channel, flags) = (word(0) as usize, word(1), word(4));
            // No shared memory was agreed on.
            if length > MAX_PACKET || flags & 0xff00_0000 != 0 {
                return self.drop_client(i);
            }
            let Some(payload) = input.get(at + HEADER..at + HEADER + length) else {
                break;
            };
            if channel == INVALID {
                if self.command(i, payload).is_none() {
                    return self.drop_client(i);
                }
            } else if let Some(p) = self.playbacks.get_mut(&channel).filter(|p| p.client == i) {
                let room = (MAX_LENGTH as usize).saturating_sub(p.queue.len());
                p.queue.extend(&payload[..length.min(room)]);
                p.requested = p.requested.saturating_sub(length as u32);
                p.written += length as u64;
            }
            at += HEADER + length;
        }
        if let Some(c) = self.clients[i].as_mut() {
            input.drain(..at);
            c.input = input;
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
                let theirs = r.u32()? & 0x0000_ffff;
                r.arbitrary()?;
                self.clients[i].as_mut()?.version = theirs.min(VERSION);
                if theirs < 13 {
                    return Some(Err(NOT_SUPPORTED));
                }
                reply.u32(VERSION);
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
                reply.string(SINK);
                match self.access {
                    Access::Record => reply.string(SOURCE),
                    Access::Play => reply.null(),
                };
                reply.u32(0);
                if version >= 15 {
                    reply.channel_map(&default_map(self.mix.1));
                }
            }
            LOOKUP_SINK | LOOKUP_SOURCE => {
                let name = r.string()??;
                let found = if command == LOOKUP_SINK {
                    [SINK, "@DEFAULT_SINK@"].contains(&name.as_str())
                } else {
                    self.access == Access::Record
                        && [SOURCE, "@DEFAULT_SOURCE@"].contains(&name.as_str())
                };
                if !found {
                    return Some(Err(NO_ENTITY));
                }
                reply.u32(DEVICE);
            }
            SINK_INFO | SOURCE_INFO => {
                let index = r.u32()?;
                let name = r.string()?;
                let source = command == SOURCE_INFO;
                let expected = if source { SOURCE } else { SINK };
                let default = if source {
                    "@DEFAULT_SOURCE@"
                } else {
                    "@DEFAULT_SINK@"
                };
                let named = name
                    .as_deref()
                    .is_some_and(|n| n == expected || n == default);
                if (index != DEVICE && !named) || (source && self.access != Access::Record) {
                    return Some(Err(NO_ENTITY));
                }
                self.device(reply, source, version);
            }
            SINK_LIST => self.device(reply, false, version),
            SOURCE_LIST => {
                if self.access == Access::Record {
                    self.device(reply, true, version);
                }
            }
            SINK_INPUT_INFO => {
                let id = r.u32()?;
                if !self.playbacks.contains_key(&id) {
                    return Some(Err(NO_ENTITY));
                }
                self.sink_input(reply, id, version);
            }
            SINK_INPUT_LIST => {
                for id in self.playbacks.keys().copied().collect::<Vec<_>>() {
                    self.sink_input(reply, id, version);
                }
            }
            SOURCE_OUTPUT_INFO => {
                let id = r.u32()?;
                if !self.records.contains_key(&id) {
                    return Some(Err(NO_ENTITY));
                }
                self.source_output(reply, id, version);
            }
            SOURCE_OUTPUT_LIST => {
                for id in self.records.keys().copied().collect::<Vec<_>>() {
                    self.source_output(reply, id, version);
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
            MODULE_LIST | SAMPLE_LIST | CARD_LIST => {}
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
                if !self.playbacks.contains_key(&id) {
                    return Some(Err(NO_ENTITY));
                }
                self.remove_playback(id);
            }
            DELETE_RECORD => {
                let id = r.u32()?;
                if !self.records.contains_key(&id) {
                    return Some(Err(NO_ENTITY));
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
                let capture = command == RECORD_RATE;
                let (layout, buffer) =
                    match (self.playbacks.get_mut(&id), self.records.get_mut(&id)) {
                        (Some(p), _) if !capture => (&mut p.layout, p.buffer),
                        (_, Some(record)) if capture => (&mut record.layout, rate / 5),
                        _ => return Some(Err(NO_ENTITY)),
                    };
                if rate == 0 || rate > 768_000 {
                    return Some(Err(INVALID_ARGUMENT));
                }
                layout.rate = rate;
                host(CLOSE, id, &[], &[]);
                open_stream(id, layout, capture, buffer)?;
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
            SET_SINK_VOLUME | SET_SOURCE_VOLUME => {
                r.u32()?;
                r.string()?;
                let volume = r.cvolume()?;
                if command == SET_SINK_VOLUME {
                    self.sink_volume = volume;
                    self.event(ON_SINK, CHANGE, DEVICE);
                } else {
                    self.source_volume = volume;
                    self.event(ON_SOURCE, CHANGE, DEVICE);
                }
            }
            SET_SINK_MUTE | SET_SOURCE_MUTE => {
                r.u32()?;
                r.string()?;
                let muted = r.bool()?;
                if command == SET_SINK_MUTE {
                    self.sink_muted = muted;
                    self.event(ON_SINK, CHANGE, DEVICE);
                } else {
                    self.source_muted = muted;
                    self.event(ON_SOURCE, CHANGE, DEVICE);
                }
            }
            SET_SINK_INPUT_VOLUME | SET_SINK_INPUT_MUTE => {
                let id = r.u32()?;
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
            // There is one of each, and Windows suspends them by itself.
            SET_DEFAULT_SINK
            | SET_DEFAULT_SOURCE
            | SUSPEND_SINK
            | SUSPEND_SOURCE
            | EXIT
            | REMOVE_CLIENT_PROPLIST => {}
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
        r.u32()?;
        r.string()?;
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
        let id = self.next;
        self.next += 1;
        let mut p = Playback {
            client: i,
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
        // The buffer of Windows holds the target, within what it mixes well.
        let frames = p.target / p.layout.frame() as u32;
        let frames = frames.clamp(p.layout.rate / 25, p.layout.rate / 2);
        let Some(buffer) = open_stream(id, &p.layout, false, frames) else {
            return Some(Err(INTERNAL));
        };
        p.buffer = buffer;
        p.requested = p.target;
        reply.u32(id).u32(id).u32(p.target);
        reply
            .u32(MAX_LENGTH)
            .u32(p.target)
            .u32(p.prebuffer)
            .u32(p.minimum);
        reply.sample_spec(p.layout.format, p.layout.channels() as u8, p.layout.rate);
        reply.channel_map(&p.layout.map);
        reply.u32(DEVICE).string(SINK).bool(false);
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
        r.u32()?;
        r.string()?;
        r.u32()?;
        let corked = r.bool()?;
        let fragment = r.u32()?;
        for _ in 0..7 {
            r.bool()?;
        }
        r.bool()?;
        r.bool()?;
        let proplist = r.proplist()?;
        r.u32()?;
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
        if self.access != Access::Record {
            return Some(Err(ACCESS));
        }
        let Some(layout) = Layout::new(format, channels, rate, &map) else {
            return Some(Err(INVALID_ARGUMENT));
        };
        let id = self.next;
        self.next += 1;
        // Half a second may wait between two reads.
        if open_stream(id, &layout, true, layout.rate / 2).is_none() {
            return Some(Err(INTERNAL));
        }
        if corked {
            host(STOP, id, &[], &[]);
        }
        let record = Record {
            client: i,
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
        reply.u32(id).u32(id).u32(MAX_LENGTH).u32(record.fragment);
        let layout = &record.layout;
        reply.sample_spec(layout.format, layout.channels() as u8, layout.rate);
        reply.channel_map(&layout.map);
        reply.u32(DEVICE).string(SOURCE).bool(false);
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

    /// Moves what waits in the streams to Windows, and asks the clients for more.
    fn play(&mut self) {
        for (&id, p) in &mut self.playbacks {
            let Some(client) = self.clients[p.client].as_mut() else {
                continue;
            };
            let frame = p.layout.frame();
            if !p.corked {
                if !p.playing
                    && p.queue.len() >= frame
                    && (p.triggered || p.queue.len() >= p.prebuffer as usize)
                {
                    p.playing = true;
                    let mut w = Writer::default();
                    w.u32(id);
                    client.control(STARTED, INVALID, &w);
                }
                if p.playing {
                    let room = (p.target / frame as u32)
                        .min(p.buffer)
                        .saturating_sub(p.padding);
                    let n = (p.queue.len() / frame).min(room as usize) * frame;
                    let gains =
                        p.layout
                            .gains(&p.volume, &self.sink_volume, p.muted || self.sink_muted);
                    let samples: Vec<u8> = p.queue.range(..n).copied().collect();
                    let samples = p.layout.to_windows(&samples, &gains);
                    if let Some(reply) = host(WRITE, id, &[], &samples) {
                        let taken = le(&reply, 0) as usize * frame;
                        p.queue.drain(..taken);
                        p.read += taken as u64;
                        p.padding = le(&reply, 4);
                    }
                }
            }
            if p.queue.len() < frame && p.padding == 0 {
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
            let missing = p.target.saturating_sub(p.waiting() + p.requested);
            if missing >= p.minimum {
                let mut w = Writer::default();
                w.u32(id).u32(missing);
                client.control(REQUEST, INVALID, &w);
                p.requested += missing;
            }
        }
    }

    /// Sends what was recorded.
    fn record(&mut self) {
        for (&id, r) in &mut self.records {
            let Some(client) = self.clients[r.client].as_mut() else {
                continue;
            };
            if r.corked {
                continue;
            }
            let Some(samples) = host(READ, id, &[], &[]) else {
                continue;
            };
            let gains =
                r.layout
                    .gains(&r.volume, &self.source_volume, r.muted || self.source_muted);
            r.layout.to_guest(&samples, &gains, &mut r.ready);
            let fragment = r.fragment as usize;
            let mut sent = 0;
            while r.ready.len() - sent >= fragment {
                client.send(id, &r.ready[sent..sent + fragment]);
                sent += fragment;
            }
            r.ready.drain(..sent);
            r.written += sent as u64;
        }
    }

    /// The sink, or the source, as `pa_sink_info` and `pa_source_info` have it.
    fn device(&self, w: &mut Writer, source: bool, version: u32) {
        let (name, description, volume, muted) = if source {
            (
                SOURCE,
                "Windows default input",
                &self.source_volume,
                self.source_muted,
            )
        } else {
            (
                SINK,
                "Windows default output",
                &self.sink_volume,
                self.sink_muted,
            )
        };
        w.u32(DEVICE).string(name).string(description);
        w.sample_spec(5, self.mix.1, self.mix.0);
        w.channel_map(&default_map(self.mix.1));
        w.u32(INVALID).cvolume(volume).bool(muted);
        // No monitor of the sink, and the source monitors none.
        w.u32(INVALID).null().usec(0).string("elfo").u32(0);
        if version >= 13 {
            w.proplist(&[("device.description".to_string(), description.into())]);
            w.usec(10_000);
        }
        if version >= 15 {
            let state = if source {
                u32::from(self.records.is_empty())
            } else {
                u32::from(self.playbacks.is_empty())
            };
            w.volume(NORMAL).u32(state).u32(NORMAL + 1).u32(INVALID);
        }
        if version >= 16 {
            w.u32(0).null();
        }
        if version >= if source { 22 } else { 21 } {
            w.u8(1).pcm_format();
        }
    }

    fn sink_input(&self, w: &mut Writer, id: u32, version: u32) {
        let Some(p) = self.playbacks.get(&id) else {
            return;
        };
        w.u32(id).string(&media_name(&p.proplist)).u32(INVALID);
        w.u32(p.client as u32).u32(DEVICE);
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
        w.u32(r.client as u32).u32(DEVICE);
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
