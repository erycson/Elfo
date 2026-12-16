//! The sequencer of the kernel (`sound/core/seq`): clients with ports, subscriptions between
//! them and queues that deliver scheduled events; the card is a client with a port for each
//! MIDI device, and is also reached through the raw MIDI device.

use super::events::{self, Decoder, Event};
use super::ports::{self, Message, Port as Device};
use super::{CLAIM, CLOSE, IOCTL, OPEN_RAW, OPEN_SEQ, POLL, PROC, RAW_INFO, READ, UNCLAIM, WRITE};
use crate::sys::errno::*;
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const SYSTEM: u8 = 0;
/// Midi Through: what is sent to it goes to whoever listens to it.
const THROUGH: u8 = 14;
/// The client of card 0.
const CARD: u8 = 16;
const USER: u8 = 128;
const SUBSCRIBERS: u8 = 254;
const BROADCAST: u8 = 255;
const CARD_NAME: &str = "Elfo Windows Audio";

/// The capabilities of a port.
const READ_CAP: u32 = 1;
const WRITE_CAP: u32 = 2;
const DUPLEX: u32 = 16;
const SUBS_READ: u32 = 32;
const SUBS_WRITE: u32 = 64;
const NO_EXPORT: u32 = 128;
const BOTH: u32 = READ_CAP | WRITE_CAP | DUPLEX | SUBS_READ | SUBS_WRITE;

/// The flags of a port and of a subscription.
const TIMESTAMP: u32 = 2;
const TIME_REAL: u32 = 4;
const EXCLUSIVE: u32 = 1;
const TIME_UPDATE: u32 = 2;

/// Events a client may have scheduled, and waiting to be read.
const OUTPUT_POOL: usize = 500;
const INPUT_POOL: usize = 2000;

/// Raw descriptors are numbered from here.
const RAW: u32 = 0x1_0000;

#[derive(Clone)]
struct Port {
    /// `struct snd_seq_port_info` as it was last set.
    info: [u8; 168],
}

impl Port {
    fn new(client: u8, port: u8, name: &str, capability: u32, kind: u32) -> Port {
        let mut info = [0u8; 168];
        (info[0], info[1]) = (client, port);
        put_text(&mut info[2..66], name);
        info[68..72].copy_from_slice(&capability.to_le_bytes());
        info[72..76].copy_from_slice(&kind.to_le_bytes());
        info[76..80].copy_from_slice(&16u32.to_le_bytes());
        Port { info }
    }

    fn capability(&self) -> u32 {
        word(&self.info, 68)
    }
}

struct Client {
    name: String,
    /// The connection of the container it is of; 0 for the kernel's own.
    owner: u32,
    pid: u32,
    /// `struct snd_seq_client_info`: what the program set.
    info: [u8; 188],
    ports: BTreeMap<u8, Port>,
    fifo: VecDeque<Event>,
    lost: u32,
    overrun: bool,
    pool_room: u32,
}

impl Client {
    fn new(name: &str, owner: u32, pid: u32) -> Client {
        Client {
            name: name.into(),
            owner,
            pid,
            info: [0; 188],
            ports: BTreeMap::new(),
            fifo: VecDeque::new(),
            lost: 0,
            overrun: false,
            pool_room: OUTPUT_POOL as u32 / 2,
        }
    }

    fn kernel(&self) -> bool {
        self.owner == 0
    }

    /// Whether the client asked for events of this type: all of them unless it named some.
    fn wants(&self, kind: u8) -> bool {
        let filter = &self.info[84..116];
        filter.iter().all(|&b| b == 0) || filter[usize::from(kind / 8)] & 1 << (kind % 8) != 0
    }
}

#[derive(Clone, Copy)]
struct Subscription {
    sender: (u8, u8),
    dest: (u8, u8),
    flags: u32,
    queue: u8,
}

struct Queue {
    owner: u8,
    name: String,
    locked: bool,
    flags: u32,
    tempo: u32,
    ppq: u32,
    skew: u32,
    running: bool,
    /// The position at `since`: ticks in 1/65536 and nanoseconds.
    tick: u128,
    real: u64,
    since: Instant,
    timer: [u8; 92],
    pending: Vec<(u64, Event)>,
}

impl Queue {
    fn new(owner: u8, number: usize) -> Queue {
        Queue {
            owner,
            name: format!("Queue-{number}"),
            locked: true,
            flags: 0,
            tempo: 500_000,
            ppq: 96,
            skew: 0x10000,
            running: false,
            tick: 0,
            real: 0,
            since: Instant::now(),
            timer: [0; 92],
            pending: Vec::new(),
        }
    }

    /// (ticks in 1/65536, nanoseconds) at `now`.
    fn position(&self, now: Instant) -> (u128, u64) {
        if !self.running {
            return (self.tick, self.real);
        }
        let passed = now.saturating_duration_since(self.since).as_nanos();
        let passed = passed * u128::from(self.skew) / 0x10000;
        let ticks = passed * u128::from(self.ppq) * 0x10000 / (u128::from(self.tempo) * 1000);
        (self.tick + ticks, self.real + passed as u64)
    }

    fn rebase(&mut self, now: Instant) {
        (self.tick, self.real) = self.position(now);
        self.since = now;
    }

    /// How long until the position reaches `time`, if the queue runs.
    fn until(&self, real: bool, time: u64, now: Instant) -> Option<Duration> {
        if !self.running {
            return None;
        }
        let (tick, at) = self.position(now);
        let ns = if real {
            u128::from(time.saturating_sub(at))
        } else {
            let left = (u128::from(time) << 16).saturating_sub(tick);
            (left * u128::from(self.tempo) * 1000).div_ceil(u128::from(self.ppq) * 0x10000)
        };
        Some(Duration::from_nanos(
            (ns * 0x10000 / u128::from(self.skew.max(1))) as u64,
        ))
    }
}

/// The buffer of a raw stream, the default of the kernel (one page).
const BUFFER: usize = 4096;

/// A raw MIDI device a process has open.
struct Raw {
    owner: u32,
    /// The process that opened it, as its container numbers it.
    pid: u32,
    port: usize,
    input: bool,
    output: bool,
    fifo: VecDeque<u8>,
}

struct Sequencer {
    devices: Vec<Device>,
    clients: BTreeMap<u8, Client>,
    subscriptions: Vec<Subscription>,
    queues: BTreeMap<u8, Queue>,
    raw: BTreeMap<u32, Raw>,
    inputs: BTreeMap<usize, (ports::Input, Decoder)>,
    outputs: BTreeMap<usize, ports::Output>,
    /// Bytes that went through each output and input substream since the card appeared.
    bytes: [BTreeMap<usize, u64>; 2],
    arriving: Sender<Message>,
    next_raw: u32,
    next_event: u64,
    /// The connection whose container holds the playback and the capture substream.
    holders: [Option<u32>; 2],
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

fn put(b: &mut [u8], at: usize, v: u32) {
    if let Some(to) = b.get_mut(at..at + 4) {
        to.copy_from_slice(&v.to_le_bytes());
    }
}

fn put_text(to: &mut [u8], text: &str) {
    let n = text.len().min(to.len().saturating_sub(1));
    to[..n].copy_from_slice(&text.as_bytes()[..n]);
    to[n..].fill(0);
}

fn text(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

impl Sequencer {
    fn new(arriving: Sender<Message>) -> Sequencer {
        let devices = ports::list();
        let mut clients = BTreeMap::new();
        let mut system = Client::new("System", 0, 0);
        let caps = READ_CAP | WRITE_CAP | SUBS_READ;
        system
            .ports
            .insert(0, Port::new(SYSTEM, 0, "Timer", caps, 0));
        system
            .ports
            .insert(1, Port::new(SYSTEM, 1, "Announce", READ_CAP | SUBS_READ, 0));
        clients.insert(SYSTEM, system);
        let mut through = Client::new("Midi Through", 0, 0);
        // MIDI generic, software and port.
        let kind = 1 << 1 | 1 << 17 | 1 << 19;
        let port = Port::new(THROUGH, 0, "Midi Through Port-0", BOTH, kind);
        through.ports.insert(0, port);
        clients.insert(THROUGH, through);
        if !devices.is_empty() {
            let mut card = Client::new(CARD_NAME, 0, 0);
            for (n, d) in devices.iter().enumerate().take(256) {
                let mut caps = 0;
                if d.output.is_some() {
                    caps |= WRITE_CAP | SUBS_WRITE;
                }
                if d.input.is_some() {
                    caps |= READ_CAP | SUBS_READ;
                }
                if d.output.is_some() && d.input.is_some() {
                    caps |= DUPLEX;
                }
                // MIDI generic, hardware and port.
                let kind = 1 << 1 | 1 << 16 | 1 << 19;
                let port = Port::new(CARD, n as u8, &d.name, caps, kind);
                card.ports.insert(n as u8, port);
            }
            clients.insert(CARD, card);
        }
        Sequencer {
            devices,
            clients,
            subscriptions: Vec::new(),
            queues: BTreeMap::new(),
            raw: BTreeMap::new(),
            inputs: BTreeMap::new(),
            outputs: BTreeMap::new(),
            bytes: Default::default(),
            arriving,
            next_raw: RAW,
            next_event: 0,
            holders: [None; 2],
        }
    }

    /// Opens and closes the devices of Windows as they gain and lose users.
    fn devices_in_use(&mut self) {
        for (n, device) in self.devices.iter().enumerate() {
            let address = (CARD, n as u8);
            let heard = self.subscriptions.iter().any(|s| s.sender == address)
                || self.raw.values().any(|r| r.port == n && r.input);
            let spoken = self.subscriptions.iter().any(|s| s.dest == address)
                || self.raw.values().any(|r| r.port == n && r.output);
            if !heard {
                self.inputs.remove(&n);
            } else if !self.inputs.contains_key(&n)
                && let Some(input) = ports::open_input(device, n, self.arriving.clone())
            {
                self.inputs.insert(n, (input, Decoder::default()));
            }
            if !spoken {
                self.outputs.remove(&n);
            }
        }
    }

    fn output(&mut self, n: usize, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.outputs.contains_key(&n)
            && let Some(device) = self.devices.get(n)
            && let Some(out) = ports::Output::open(device, n, self.arriving.clone())
        {
            self.outputs.insert(n, out);
        }
        if let Some(out) = self.outputs.get(&n) {
            out.send(bytes);
        }
    }

    fn arrived(&mut self, message: Message) {
        let (n, bytes, filled) = match message {
            Message::Bytes(n, bytes) => (n, bytes, None),
            Message::Filled(n, bytes, header) => (n, bytes, Some(header)),
        };
        let Some((input, decoder)) = self.inputs.get_mut(&n) else {
            return;
        };
        *self.bytes[1].entry(n).or_default() += bytes.len() as u64;
        if let Some(header) = filled {
            input.again(header);
        }
        let events = decoder.push(&bytes);
        for raw in self.raw.values_mut() {
            if raw.port == n && raw.input && raw.fifo.len() < 1 << 16 {
                raw.fifo.extend(&bytes);
            }
        }
        for mut e in events {
            e.set_source((CARD, n as u8));
            e.set_dest((SUBSCRIBERS, 0));
            self.route(e, 0);
        }
    }

    /// Sends an event from the system, for those who watch clients, ports and subscriptions.
    fn announce(&mut self, kind: u8, data: [u8; 4]) {
        let mut e = Event::new(kind);
        e.head[16..20].copy_from_slice(&data);
        e.set_source((SYSTEM, 1));
        e.set_dest((SUBSCRIBERS, 0));
        self.route(e, 0);
    }

    /// Delivers an event to where it goes. `depth` ends loops of subscriptions.
    fn route(&mut self, mut e: Event, depth: u32) -> i64 {
        if depth > 8 {
            return 0;
        }
        match e.dest().0 {
            SUBSCRIBERS => {
                let source = e.source();
                let to: Vec<Subscription> = self
                    .subscriptions
                    .iter()
                    .filter(|s| s.sender == source)
                    .copied()
                    .collect();
                for s in to {
                    let mut e = e.clone();
                    e.set_dest(s.dest);
                    if s.flags & TIME_UPDATE != 0 {
                        self.stamp(&mut e, s.queue, s.flags & TIME_REAL != 0);
                    }
                    self.deliver(e, depth);
                }
                0
            }
            BROADCAST => {
                let source = e.source().0;
                let to: Vec<(u8, u8)> = self
                    .clients
                    .iter()
                    .filter(|c| *c.0 != source && !c.1.kernel())
                    .flat_map(|c| c.1.ports.keys().map(|&p| (*c.0, p)))
                    .collect();
                for dest in to {
                    e.set_dest(dest);
                    self.deliver(e.clone(), depth);
                }
                0
            }
            _ => self.deliver(e, depth),
        }
    }

    fn stamp(&self, e: &mut Event, queue: u8, real: bool) {
        if let Some(q) = self.queues.get(&queue) {
            let (tick, at) = q.position(Instant::now());
            e.set_time(queue, real, if real { at } else { (tick >> 16) as u64 });
        }
    }

    fn deliver(&mut self, mut e: Event, depth: u32) -> i64 {
        let (client, port) = e.dest();
        let Some(info) = self
            .clients
            .get(&client)
            .and_then(|c| c.ports.get(&port))
            .map(|p| p.info)
        else {
            return -ENOENT;
        };
        match client {
            SYSTEM => {
                if port == 0 {
                    self.control(&e, None);
                }
            }
            THROUGH => {
                e.set_source((THROUGH, 0));
                e.set_dest((SUBSCRIBERS, 0));
                return self.route(e, depth + 1);
            }
            CARD => {
                let bytes = e.midi();
                *self.bytes[0].entry(port.into()).or_default() += bytes.len() as u64;
                self.output(port.into(), &bytes);
            }
            _ => {
                let flags = word(&info, 104);
                if flags & TIMESTAMP != 0 {
                    self.stamp(&mut e, info[108], flags & TIME_REAL != 0);
                }
                if let Some(c) = self.clients.get_mut(&client)
                    && c.wants(e.kind())
                {
                    if c.fifo.len() >= INPUT_POOL {
                        c.overrun = true;
                        c.lost += 1;
                    } else {
                        c.fifo.push_back(e);
                    }
                }
            }
        }
        0
    }

    /// An event for the timer of the system: the control of a queue. `at` is the position it
    /// was scheduled for.
    fn control(&mut self, e: &Event, at: Option<(bool, u64)>) {
        let data = e.payload();
        let (number, value) = (data[0], word(data, 4));
        let Some(q) = self.queues.get_mut(&number) else {
            return;
        };
        let now = Instant::now();
        q.rebase(now);
        // A change of tempo counts from its tick, not from when it was handled.
        if let (events::TEMPO, Some((false, tick))) = (e.kind(), at)
            && q.running
        {
            let late = q.tick.saturating_sub(u128::from(tick) << 16);
            let ns = late * u128::from(q.tempo) * 1000 / (u128::from(q.ppq) * 0x10000);
            q.tick = u128::from(tick) << 16;
            q.tick += ns * u128::from(q.ppq) * 0x10000 / (u128::from(value.max(1)) * 1000);
        }
        match e.kind() {
            events::START => {
                (q.tick, q.real, q.running) = (0, 0, true);
            }
            events::CONTINUE => q.running = true,
            events::STOP => q.running = false,
            events::TEMPO => q.tempo = value.max(1),
            events::SETPOS_TICK => q.tick = u128::from(value) << 16,
            events::SETPOS_TIME => {
                q.real = u64::from(value) * 1_000_000_000 + u64::from(word(data, 8));
            }
            events::QUEUE_SKEW => q.skew = value.max(1),
            _ => {}
        }
    }

    /// Delivers the scheduled events that are due, and says when the next one is.
    fn due(&mut self) -> Duration {
        loop {
            let now = Instant::now();
            let mut next = Duration::from_secs(1);
            // The first of those due, by time, then by the order they were sent.
            let mut first: Option<(u8, usize, u64, u64)> = None;
            for (&number, q) in &self.queues {
                for (at, (order, e)) in q.pending.iter().enumerate() {
                    let time = e.time();
                    match q.until(e.flags() & events::REAL != 0, time, now) {
                        Some(wait) if wait.is_zero() => {
                            if first.is_none_or(|f| (time, *order) < (f.2, f.3)) {
                                first = Some((number, at, time, *order));
                            }
                        }
                        Some(wait) => next = next.min(wait),
                        None => {}
                    }
                }
            }
            let Some((number, at, time, _)) = first else {
                return next;
            };
            let Some(q) = self.queues.get_mut(&number) else {
                return next;
            };
            let (_, mut e) = q.pending.remove(at);
            let real = e.flags() & events::REAL != 0;
            if e.kind() == events::NOTE {
                // A note is its start, and its end after the duration (ms in real time).
                let mut off = e.clone();
                off.head[0] = events::NOTEOFF;
                off.head[18] = off.head[19];
                let length = u64::from(e.duration()) * if real { 1_000_000 } else { 1 };
                off.set_time(number, real, time + length);
                self.next_event += 1;
                if let Some(q) = self.queues.get_mut(&number) {
                    q.pending.push((self.next_event, off));
                }
                e.head[0] = events::NOTEON;
            }
            if e.dest() == (SYSTEM, 0) {
                self.control(&e, Some((real, time)));
            } else {
                self.route(e, 0);
            }
        }
    }

    fn scheduled(&self, client: u8) -> usize {
        self.queues
            .values()
            .flat_map(|q| &q.pending)
            .filter(|p| p.1.source().0 == client)
            .count()
    }

    /// Takes one event a client writes; its result when it fails.
    fn accept(&mut self, client: u8, mut e: Event) -> i64 {
        e.head[12] = client;
        let (dest, port) = e.dest();
        if dest < SUBSCRIBERS && dest != client && dest != SYSTEM {
            let allowed = self
                .clients
                .get(&dest)
                .and_then(|c| c.ports.get(&port))
                .map(|p| p.capability() & WRITE_CAP != 0);
            match allowed {
                Some(true) => {}
                Some(false) => return -EPERM,
                None => return -ENOENT,
            }
        }
        if e.queue() == events::DIRECT {
            return self.route(e, 0);
        }
        let number = e.queue();
        let Some(q) = self.queues.get(&number) else {
            return -EINVAL;
        };
        if e.flags() & events::RELATIVE != 0 {
            let real = e.flags() & events::REAL != 0;
            let (tick, at) = q.position(Instant::now());
            let base = if real { at } else { (tick >> 16) as u64 };
            let time = base + e.time();
            e.set_time(number, real, time);
        }
        self.next_event += 1;
        if let Some(q) = self.queues.get_mut(&number) {
            q.pending.push((self.next_event, e));
        }
        0
    }

    fn write(&mut self, client: u8, bytes: &[u8]) -> i64 {
        let mut done = 0;
        while done < bytes.len() {
            let Some((e, length)) = Event::parse(&bytes[done..]) else {
                return if done > 0 { done as i64 } else { -EINVAL };
            };
            if e.queue() != events::DIRECT && self.scheduled(client) >= OUTPUT_POOL {
                return if done > 0 { done as i64 } else { -EAGAIN };
            }
            let r = self.accept(client, e);
            if r < 0 {
                return if done > 0 { done as i64 } else { r };
            }
            done += length;
            // What is due goes before what follows, as each event is dispatched on its own.
            self.due();
        }
        done as i64
    }

    fn read(&mut self, client: u8, max: usize, out: &mut Vec<u8>) -> i64 {
        let Some(c) = self.clients.get_mut(&client) else {
            return -ENODEV;
        };
        if c.overrun {
            c.overrun = false;
            return -ENOSPC;
        }
        while let Some(e) = c.fifo.front() {
            let bytes = e.encoded();
            if out.len() + bytes.len() > max {
                break;
            }
            out.extend_from_slice(&bytes);
            c.fifo.pop_front();
        }
        if out.is_empty() {
            if c.fifo.is_empty() { -EAGAIN } else { -EINVAL }
        } else {
            out.len() as i64
        }
    }

    fn open(&mut self, owner: u32, pid: u32) -> i64 {
        let Some(n) = (USER..USER + 64).find(|n| !self.clients.contains_key(n)) else {
            return -ENOMEM;
        };
        let name = format!("Client-{n}");
        self.clients.insert(n, Client::new(&name, owner, pid));
        self.announce(events::CLIENT_START, [n, 0, 0, 0]);
        n.into()
    }

    fn remove_port(&mut self, client: u8, port: u8) -> bool {
        let address = (client, port);
        let ended: Vec<Subscription> = self
            .subscriptions
            .iter()
            .filter(|s| s.sender == address || s.dest == address)
            .copied()
            .collect();
        for s in ended {
            self.unsubscribe(s.sender, s.dest);
        }
        let had = self
            .clients
            .get_mut(&client)
            .is_some_and(|c| c.ports.remove(&port).is_some());
        if had {
            self.announce(events::PORT_EXIT, [client, port, 0, 0]);
        }
        had
    }

    fn remove_client(&mut self, client: u8) {
        let ports: Vec<u8> = self
            .clients
            .get(&client)
            .map(|c| c.ports.keys().copied().collect())
            .unwrap_or_default();
        for port in ports {
            self.remove_port(client, port);
        }
        if self.clients.remove(&client).is_some() {
            self.queues.retain(|_, q| q.owner != client);
            for q in self.queues.values_mut() {
                q.pending.retain(|p| p.1.source().0 != client);
            }
            self.announce(events::CLIENT_EXIT, [client, 0, 0, 0]);
        }
    }

    fn unsubscribe(&mut self, sender: (u8, u8), dest: (u8, u8)) -> bool {
        let before = self.subscriptions.len();
        self.subscriptions
            .retain(|s| s.sender != sender || s.dest != dest);
        let ended = self.subscriptions.len() != before;
        if ended {
            let data = [sender.0, sender.1, dest.0, dest.1];
            self.announce(events::PORT_UNSUBSCRIBED, data);
            self.devices_in_use();
        }
        ended
    }

    fn client_info(&self, n: u8, info: &mut [u8]) -> i64 {
        let Some(c) = self.clients.get(&n) else {
            return -ENOENT;
        };
        let length = info.len().min(c.info.len());
        info[..length].copy_from_slice(&c.info[..length]);
        put(info, 0, n.into());
        // `SNDRV_SEQ_USER_CLIENT` 1, `KERNEL_CLIENT` 2.
        put(info, 4, if c.kernel() { 2 } else { 1 });
        put_text(&mut info[8..72], &c.name);
        put(info, 116, c.ports.len() as u32);
        put(info, 120, c.lost);
        let card = if n == CARD { 0 } else { u32::MAX };
        put(info, 124, card);
        put(info, 128, if c.kernel() { u32::MAX } else { c.pid });
        0
    }

    /// An ioctl of the sequencer by the client `me`, on the bytes of its argument.
    fn ioctl(&mut self, me: u8, nr: u32, a: &mut [u8]) -> i64 {
        // Enough for every structure read below.
        let need = match nr {
            0x00 | 0x01 | 0x04 => 4,
            0x02 => 24,
            0x03 => 16,
            0x10 | 0x11 | 0x51 => 188,
            0x20..=0x23 | 0x52 => 168,
            0x30 | 0x31 => 80,
            0x32..=0x36 => 140,
            0x40 => 28,
            0x41 | 0x42 => 20,
            0x49 | 0x4a => 12,
            0x4b | 0x4c => 28,
            0x4f | 0x50 => 32,
            _ => 4,
        };
        if a.len() < need {
            return -EINVAL;
        }
        match nr {
            // PVERSION: 1.0.2, without the MIDI 2.0 events.
            0x00 => put(a, 0, 0x0001_0002),
            0x01 => put(a, 0, me.into()),
            0x02 => {
                let users = self.clients.len() as u32;
                for (at, v) in [32, 192, 254, 254, users, self.queues.len() as u32]
                    .into_iter()
                    .enumerate()
                {
                    put(a, at * 4, v);
                }
            }
            0x03 => {
                a[1..4].fill(0);
                a[2] = 0;
            }
            0x04 => {}
            0x10 => return self.client_info(word(a, 0) as u8, a),
            0x11 => {
                if word(a, 0) != u32::from(me) {
                    return -EPERM;
                }
                let name = text(&a[8..72]);
                if let Some(c) = self.clients.get_mut(&me) {
                    let length = a.len().min(c.info.len());
                    c.info[..length].copy_from_slice(&a[..length]);
                    if !name.is_empty() {
                        c.name = name;
                    }
                }
                self.announce(events::CLIENT_CHANGE, [me, 0, 0, 0]);
            }
            0x20 => {
                let Some(c) = self.clients.get_mut(&me) else {
                    return -ENODEV;
                };
                if a[0] != me {
                    return -EPERM;
                }
                let given = word(a, 104) & 1 != 0;
                let port = if given {
                    if c.ports.contains_key(&a[1]) {
                        return -EBUSY;
                    }
                    a[1]
                } else {
                    let Some(free) = (0..254).find(|p| !c.ports.contains_key(p)) else {
                        return -ENOMEM;
                    };
                    free
                };
                a[1] = port;
                let mut p = Port { info: [0; 168] };
                let length = a.len().min(168);
                p.info[..length].copy_from_slice(&a[..length]);
                c.ports.insert(port, p);
                self.announce(events::PORT_START, [me, port, 0, 0]);
            }
            0x21 => {
                if a[0] != me {
                    return -EPERM;
                }
                if !self.remove_port(me, a[1]) {
                    return -ENOENT;
                }
            }
            0x22 => {
                let Some(p) = self.clients.get(&a[0]).and_then(|c| c.ports.get(&a[1])) else {
                    return -ENOENT;
                };
                let (address, length) = ((a[0], a[1]), a.len().min(168));
                a[..length].copy_from_slice(&p.info[..length]);
                let reading = self.subscriptions.iter().filter(|s| s.sender == address);
                put(a, 88, reading.count() as u32);
                let writing = self.subscriptions.iter().filter(|s| s.dest == address);
                put(a, 92, writing.count() as u32);
            }
            0x23 => {
                if a[0] != me {
                    return -EPERM;
                }
                let port = a[1];
                let Some(p) = self
                    .clients
                    .get_mut(&me)
                    .and_then(|c| c.ports.get_mut(&port))
                else {
                    return -ENOENT;
                };
                let length = a.len().min(168);
                p.info[..length].copy_from_slice(&a[..length]);
                self.announce(events::PORT_CHANGE, [me, port, 0, 0]);
            }
            0x30 => {
                let s = Subscription {
                    sender: (a[0], a[1]),
                    dest: (a[2], a[3]),
                    flags: word(a, 8),
                    queue: a[12],
                };
                let capability = |at: (u8, u8)| {
                    self.clients
                        .get(&at.0)
                        .and_then(|c| c.ports.get(&at.1))
                        .map(Port::capability)
                };
                let (Some(from), Some(to)) = (capability(s.sender), capability(s.dest)) else {
                    return -EINVAL;
                };
                // A port that does not take subscriptions is subscribed only by its owner.
                if (s.sender.0 != me && from & (READ_CAP | SUBS_READ) != READ_CAP | SUBS_READ)
                    || (s.dest.0 != me && to & (WRITE_CAP | SUBS_WRITE) != WRITE_CAP | SUBS_WRITE)
                {
                    return -EPERM;
                }
                let taken = self.subscriptions.iter().any(|o| {
                    (o.sender == s.sender && o.dest == s.dest)
                        || ((o.flags | s.flags) & EXCLUSIVE != 0
                            && (o.sender == s.sender || o.dest == s.dest))
                });
                if taken {
                    return -EBUSY;
                }
                self.subscriptions.push(s);
                self.devices_in_use();
                let data = [s.sender.0, s.sender.1, s.dest.0, s.dest.1];
                self.announce(events::PORT_SUBSCRIBED, data);
            }
            0x31 => {
                if !self.unsubscribe((a[0], a[1]), (a[2], a[3])) {
                    return -ENOENT;
                }
            }
            // Create a queue, or get the one of a name.
            0x32 | 0x36 => {
                let name = text(&a[12..76]);
                let number = if nr == 0x36 {
                    let found = self.queues.iter().find(|q| q.1.name == name);
                    let Some(found) = found else {
                        return -EINVAL;
                    };
                    *found.0
                } else {
                    let Some(n) = (0..32).find(|n| !self.queues.contains_key(n)) else {
                        return -ENOMEM;
                    };
                    let mut q = Queue::new(me, n.into());
                    q.locked = a[8] & 1 != 0;
                    q.flags = word(a, 76);
                    if !name.is_empty() {
                        q.name = name;
                    }
                    self.queues.insert(n, q);
                    n
                };
                return self.queue_info(number, a);
            }
            0x33 => {
                let n = word(a, 0) as u8;
                if self.queues.get(&n).is_none_or(|q| q.owner != me) {
                    return -EINVAL;
                }
                self.queues.remove(&n);
            }
            0x34 => return self.queue_info(word(a, 0) as u8, a),
            0x35 => {
                let Some(q) = self.queues.get_mut(&(word(a, 0) as u8)) else {
                    return -EINVAL;
                };
                if q.locked && q.owner != me {
                    return -EPERM;
                }
                q.locked = a[8] & 1 != 0;
                q.flags = word(a, 76);
                let name = text(&a[12..76]);
                if !name.is_empty() {
                    q.name = name;
                }
            }
            0x40..=0x4a => {
                let Some(q) = self.queues.get_mut(&(word(a, 0) as u8)) else {
                    return -EINVAL;
                };
                let now = Instant::now();
                match nr {
                    0x40 => {
                        if a.len() < 28 {
                            return -EINVAL;
                        }
                        let (tick, real) = q.position(now);
                        put(a, 4, q.pending.len() as u32);
                        put(a, 8, (tick >> 16) as u32);
                        put(a, 12, (real / 1_000_000_000) as u32);
                        put(a, 16, (real % 1_000_000_000) as u32);
                        put(a, 20, q.running.into());
                        put(a, 24, q.flags);
                    }
                    0x41 => {
                        put(a, 4, q.tempo);
                        put(a, 8, q.ppq);
                        put(a, 12, q.skew);
                        put(a, 16, 0x10000);
                    }
                    0x42 => {
                        q.rebase(now);
                        q.tempo = word(a, 4).max(1);
                        // The resolution cannot change while the queue runs.
                        let ppq = word(a, 8).max(1);
                        if ppq != q.ppq {
                            if q.running {
                                return -EBUSY;
                            }
                            q.ppq = ppq;
                        }
                        if word(a, 16) == 0x10000 && word(a, 12) != 0 {
                            q.skew = word(a, 12);
                        }
                    }
                    0x45 => {
                        let length = a.len().min(q.timer.len());
                        a[4..length].copy_from_slice(&q.timer[4..length]);
                    }
                    0x46 => {
                        let length = a.len().min(q.timer.len());
                        q.timer[..length].copy_from_slice(&a[..length]);
                    }
                    0x49 => {
                        put(a, 4, me.into());
                        put(a, 8, (q.owner == me).into());
                    }
                    0x4a => {}
                    _ => return -ENOTTY,
                }
            }
            0x4b => {
                let n = word(a, 0) as u8;
                let Some(c) = self.clients.get(&n) else {
                    return -ENOENT;
                };
                let (room, waiting) = (c.pool_room, c.fifo.len());
                let free = OUTPUT_POOL.saturating_sub(self.scheduled(n));
                for (at, v) in [
                    OUTPUT_POOL,
                    INPUT_POOL,
                    room as usize,
                    free,
                    INPUT_POOL.saturating_sub(waiting),
                ]
                .into_iter()
                .enumerate()
                {
                    put(a, 4 + at * 4, v as u32);
                }
            }
            0x4c => {
                if let Some(c) = self.clients.get_mut(&me) {
                    c.pool_room = word(a, 12).clamp(1, OUTPUT_POOL as u32);
                }
            }
            0x4e => {
                let mode = word(a, 0);
                if mode & 1 != 0
                    && let Some(c) = self.clients.get_mut(&me)
                {
                    c.fifo.clear();
                }
                if mode & 2 != 0 {
                    for q in self.queues.values_mut() {
                        // With `IGNORE_OFF`, the notes that sound still end.
                        q.pending.retain(|p| {
                            p.1.source().0 != me
                                || (mode & 0x100 != 0 && p.1.kind() == events::NOTEOFF)
                        });
                    }
                }
            }
            // Query and get subscriptions.
            0x4f => {
                let root = (a[0], a[1]);
                let write = word(a, 4) != 0;
                let index = word(a, 8) as usize;
                let mine: Vec<&Subscription> = self
                    .subscriptions
                    .iter()
                    .filter(|s| root == if write { s.dest } else { s.sender })
                    .collect();
                let Some(s) = mine.get(index) else {
                    return -ENOENT;
                };
                let other = if write { s.sender } else { s.dest };
                (a[16], a[17], a[18]) = (other.0, other.1, s.queue);
                put(a, 12, mine.len() as u32);
                put(a, 20, s.flags);
            }
            0x50 => {
                let (sender, dest) = ((a[0], a[1]), (a[2], a[3]));
                let found = self
                    .subscriptions
                    .iter()
                    .find(|s| s.sender == sender && s.dest == dest);
                let Some(s) = found else {
                    return -ENOENT;
                };
                put(a, 8, s.flags);
                a[12] = s.queue;
            }
            0x51 => {
                let after = word(a, 0) as i32;
                let next = self.clients.keys().find(|&&n| i32::from(n) > after);
                let Some(&next) = next else {
                    return -ENOENT;
                };
                return self.client_info(next, a);
            }
            0x52 => {
                let (client, port) = (a[0], a[1]);
                let from = port.wrapping_add(1);
                let next = self
                    .clients
                    .get(&client)
                    .and_then(|c| c.ports.range(from..).next());
                let Some((_, p)) = next else {
                    return -ENOENT;
                };
                let length = a.len().min(168);
                a[..length].copy_from_slice(&p.info[..length]);
            }
            _ => return -ENOTTY,
        }
        0
    }

    fn queue_info(&self, number: u8, a: &mut [u8]) -> i64 {
        let Some(q) = self.queues.get(&number) else {
            return -EINVAL;
        };
        a.fill(0);
        put(a, 0, number.into());
        put(a, 4, q.owner.into());
        a[8] = q.locked.into();
        put_text(&mut a[12..76], &q.name);
        put(a, 76, q.flags);
        0
    }

    /// `struct snd_rawmidi_info` of the subdevice and stream it asks for.
    fn raw_info(&self, a: &mut [u8]) -> i64 {
        if a.len() < 204 {
            return -EINVAL;
        }
        let (device, sub, stream) = (word(a, 0), word(a, 4) as usize, word(a, 8));
        if device != 0 || self.devices.is_empty() || stream > 1 {
            return -ENOENT;
        }
        let has = |d: &Device| match stream {
            0 => d.output.is_some(),
            _ => d.input.is_some(),
        };
        let count = self.devices.iter().filter(|d| has(d)).count();
        if count == 0 {
            return -ENOENT;
        }
        let Some(d) = self.devices.get(sub).filter(|d| has(d)) else {
            return -ENXIO;
        };
        let busy = self
            .devices
            .iter()
            .enumerate()
            .filter(|(n, d)| has(d) && self.raw_busy(*n, stream == 1))
            .count();
        let mut flags = 0;
        for d in &self.devices {
            flags |= u32::from(d.output.is_some()) | u32::from(d.input.is_some()) << 1;
        }
        if self
            .devices
            .iter()
            .any(|d| d.output.is_some() && d.input.is_some())
        {
            flags |= 4;
        }
        a[12..].fill(0);
        put(a, 12, 0);
        put(a, 16, flags);
        put_text(&mut a[20..84], "Elfo");
        put_text(&mut a[84..164], CARD_NAME);
        put_text(&mut a[164..196], &d.name);
        put(a, 196, self.devices.len() as u32);
        put(a, 200, (count - busy) as u32);
        0
    }

    fn raw_busy(&self, port: usize, input: bool) -> bool {
        self.raw
            .values()
            .any(|r| r.port == port && if input { r.input } else { r.output })
    }

    /// Opens the raw device: `directions` 1 to write and 2 to read, on the preferred
    /// subdevice or any free one.
    fn open_raw(&mut self, owner: u32, directions: u32, preferred: u32, pid: u32) -> i64 {
        let (output, input) = (directions & 1 != 0, directions & 2 != 0);
        let fits = |n: usize, s: &Sequencer| {
            let d = &s.devices[n];
            (!output || d.output.is_some()) && (!input || d.input.is_some())
        };
        let free = |n: usize, s: &Sequencer| {
            let address = (CARD, n as u8);
            // The sequencer holds the streams of the ports it subscribed.
            let sequenced = s
                .subscriptions
                .iter()
                .any(|o| (output && o.dest == address) || (input && o.sender == address));
            !sequenced && !(output && s.raw_busy(n, false)) && !(input && s.raw_busy(n, true))
        };
        let all: Vec<usize> = (0..self.devices.len()).filter(|&n| fits(n, self)).collect();
        if all.is_empty() {
            return -ENODEV;
        }
        let port = all
            .iter()
            .copied()
            .filter(|&n| preferred == u32::MAX || n == preferred as usize)
            .find(|&n| free(n, self));
        let Some(port) = port else {
            return -EAGAIN;
        };
        self.next_raw += 1;
        self.raw.insert(
            self.next_raw,
            Raw {
                owner,
                pid,
                port,
                input,
                output,
                fifo: VecDeque::new(),
            },
        );
        self.devices_in_use();
        self.next_raw.into()
    }

    fn raw_ioctl(&mut self, id: u32, nr: u32, a: &mut [u8]) -> i64 {
        let Some(raw) = self.raw.get_mut(&id) else {
            return -ENODEV;
        };
        if a.len() < 4 {
            return -EINVAL;
        }
        match nr {
            0x00 => put(a, 0, 0x0002_0002),
            0x01 => {
                if a.len() < 12 {
                    return -EINVAL;
                }
                let port = raw.port as u32;
                put(a, 0, 0);
                put(a, 4, port);
                return self.raw_info(a);
            }
            // USER_PVERSION, PARAMS.
            0x02 | 0x10 => {}
            0x20 => {
                if a.len() < 40 {
                    return -EINVAL;
                }
                let input = word(a, 0) == 1;
                let avail = if input { raw.fifo.len() } else { BUFFER };
                a[8..].fill(0);
                put(a, 24, avail as u32);
            }
            // Drop and drain: the device takes what is written as it comes.
            0x30 => {
                if word(a, 0) == 1 {
                    raw.fifo.clear();
                }
            }
            0x31 => {}
            _ => return -ENOTTY,
        }
        0
    }

    fn close(&mut self, id: u32) {
        if id >= RAW {
            self.raw.remove(&id);
        } else {
            self.remove_client(id as u8);
        }
        self.devices_in_use();
    }

    /// A connection ended: its container is gone.
    fn gone(&mut self, owner: u32) {
        let clients: Vec<u8> = self
            .clients
            .iter()
            .filter(|c| c.1.owner == owner)
            .map(|c| *c.0)
            .collect();
        for n in clients {
            self.remove_client(n);
        }
        self.raw.retain(|_, r| r.owner != owner);
        for holder in &mut self.holders {
            holder.take_if(|h| *h == owner);
        }
        self.devices_in_use();
    }

    /// `/proc/asound/seq/clients`.
    fn proc_clients(&self) -> String {
        let users = self.clients.values().filter(|c| !c.kernel()).count();
        let mut out = format!(
            "Client info\n  cur  clients : {}\n  peak clients : {}\n  max  clients : 192\n\n",
            self.clients.len(),
            self.clients.len().max(users)
        );
        // As the kernel: reading and writing (capital when others may subscribe), whether the
        // port may be given to others, and duplex.
        let way = |c: u32, can: u32, subs: u32, ch: char| match (c & can != 0, c & subs != 0) {
            (false, _) => '-',
            (true, false) => ch,
            (true, true) => ch.to_ascii_uppercase(),
        };
        for (n, c) in &self.clients {
            let kind = if c.kernel() { "Kernel" } else { "User" };
            out += &format!("Client {n:3} : \"{}\" [{kind}]\n", c.name);
            for (p, port) in &c.ports {
                let cap = port.capability();
                out += &format!(
                    "  Port {p:3} : \"{}\" ({}{}{}{})\n",
                    text(&port.info[2..66]),
                    way(cap, READ_CAP, SUBS_READ, 'r'),
                    way(cap, WRITE_CAP, SUBS_WRITE, 'w'),
                    if cap & NO_EXPORT != 0 { '-' } else { 'e' },
                    if cap & DUPLEX != 0 { 'X' } else { '-' },
                );
                let to: Vec<String> = self
                    .subscriptions
                    .iter()
                    .filter(|s| s.sender == (*n, *p))
                    .map(|s| format!("{}:{}", s.dest.0, s.dest.1))
                    .collect();
                if !to.is_empty() {
                    out += &format!("    Connecting To: {}\n", to.join(", "));
                }
                let from: Vec<String> = self
                    .subscriptions
                    .iter()
                    .filter(|s| s.dest == (*n, *p))
                    .map(|s| format!("{}:{}", s.sender.0, s.sender.1))
                    .collect();
                if !from.is_empty() {
                    out += &format!("    Connected From: {}\n", from.join(", "));
                }
            }
        }
        out
    }

    /// `/proc/asound/card0/midi0`.
    /// `/proc/asound/card0/midi0`, as `snd_rawmidi_proc_info_read` writes it.
    fn proc_midi(&self) -> String {
        let mut out = format!("{CARD_NAME}\n\n");
        for (title, count, input) in [("Output", "Tx", false), ("Input", "Rx", true)] {
            for (n, d) in self.devices.iter().enumerate() {
                if if input { d.input } else { d.output }.is_none() {
                    continue;
                }
                let bytes = self.bytes[usize::from(input)].get(&n).unwrap_or(&0);
                out += &format!("{title} {n}\n  {count} bytes     : {bytes}\n");
                let open = self
                    .raw
                    .values()
                    .find(|r| r.port == n && if input { r.input } else { r.output });
                let Some(raw) = open else {
                    continue;
                };
                out += &format!("  Owner PID    : {}\n", raw.pid);
                if input {
                    let avail = raw.fifo.len();
                    out += &format!("  Buffer size  : {BUFFER}\n  Avail        : {avail}\n");
                    out += "  Overruns     : 0\n";
                } else {
                    out += &format!("  Mode         : native\n  Buffer size  : {BUFFER}\n");
                    out += &format!("  Avail        : {BUFFER}\n");
                }
            }
        }
        out
    }

    /// A request of the connection `owner`: a result and data.
    fn request(&mut self, owner: u32, request: &[u8], out: &mut Vec<u8>) -> i64 {
        let Some((&op, body)) = request.split_first() else {
            return -EINVAL;
        };
        let id = word(body, 0);
        let rest = body.get(4..).unwrap_or_default();
        match op {
            OPEN_SEQ => self.open(owner, id),
            OPEN_RAW => self.open_raw(owner, id, word(rest, 0), word(rest, 4)),
            CLOSE => {
                self.close(id);
                0
            }
            IOCTL => {
                let nr = word(rest, 0);
                out.extend_from_slice(rest.get(4..).unwrap_or_default());
                if id >= RAW {
                    self.raw_ioctl(id, nr, out)
                } else {
                    self.ioctl(id as u8, nr, out)
                }
            }
            WRITE if id >= RAW => {
                let Some(port) = self.raw.get(&id).filter(|r| r.output).map(|r| r.port) else {
                    return -EBADF;
                };
                *self.bytes[0].entry(port).or_default() += rest.len() as u64;
                // A device of Windows takes whole messages.
                let mut decoder = Decoder::default();
                let messages = decoder.push(rest);
                for e in messages {
                    let bytes = e.midi();
                    self.output(port, &bytes);
                }
                rest.len() as i64
            }
            WRITE => self.write(id as u8, rest),
            READ if id >= RAW => {
                let max = word(rest, 0) as usize;
                let Some(raw) = self.raw.get_mut(&id).filter(|r| r.input) else {
                    return -EBADF;
                };
                let n = raw.fifo.len().min(max);
                out.extend(raw.fifo.drain(..n));
                if n == 0 && max > 0 { -EAGAIN } else { n as i64 }
            }
            READ => self.read(id as u8, word(rest, 0) as usize, out),
            // Bit 0: there is something to read; bit 1: there is room to write.
            POLL if id >= RAW => self.raw.get(&id).map_or(-ENODEV, |r| {
                i64::from(!r.fifo.is_empty()) | i64::from(r.output) << 1
            }),
            POLL => {
                let id = id as u8;
                let Some(c) = self.clients.get(&id) else {
                    return -ENODEV;
                };
                let room = OUTPUT_POOL.saturating_sub(self.scheduled(id));
                i64::from(!c.fifo.is_empty()) | i64::from(room >= c.pool_room as usize) << 1
            }
            // Within one container its own processes settle who holds the substream.
            CLAIM => {
                let holder = &mut self.holders[(id & 1) as usize];
                if holder.is_some_and(|h| h != owner) {
                    return -EBUSY;
                }
                *holder = Some(owner);
                0
            }
            UNCLAIM => {
                self.holders[(id & 1) as usize].take_if(|h| *h == owner);
                0
            }
            RAW_INFO => {
                out.extend_from_slice(body);
                self.raw_info(out)
            }
            PROC => {
                let text = if id == 0 {
                    self.proc_clients()
                } else {
                    self.proc_midi()
                };
                out.extend_from_slice(text.as_bytes());
                0
            }
            _ => -EINVAL,
        }
    }
}

/// The sequencer and the thread that delivers what is scheduled and what arrives.
pub struct Shared {
    sequencer: Mutex<Sequencer>,
    changed: Condvar,
}

impl Shared {
    pub fn start() -> Arc<Shared> {
        let (arriving, arrived): (Sender<Message>, Receiver<Message>) = channel();
        let shared = Arc::new(Shared {
            sequencer: Mutex::new(Sequencer::new(arriving)),
            changed: Condvar::new(),
        });
        let input = shared.clone();
        std::thread::spawn(move || {
            while let Ok(message) = arrived.recv() {
                input.lock().arrived(message);
            }
        });
        let clock = shared.clone();
        std::thread::spawn(move || {
            let mut sequencer = clock.lock();
            loop {
                let wait = sequencer.due();
                sequencer = clock
                    .changed
                    .wait_timeout(sequencer, wait)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        });
        shared
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Sequencer> {
        self.sequencer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The reply to a request of the connection `owner`: 1, a result and data.
    pub fn request(&self, owner: u32, request: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        let result = self.lock().request(owner, request, &mut data) as i32;
        self.changed.notify_one();
        let mut reply = vec![1u8];
        reply.extend_from_slice(&result.to_le_bytes());
        reply.extend_from_slice(&data);
        reply
    }

    pub fn gone(&self, owner: u32) {
        self.lock().gone(owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(s: &mut Sequencer, client: u8, capability: u32) -> u8 {
        let mut info = [0u8; 168];
        info[0] = client;
        put(&mut info, 68, capability);
        assert_eq!(s.ioctl(client, 0x20, &mut info), 0);
        info[1]
    }

    #[test]
    fn events_reach_subscribers_when_they_are_due() {
        let (arriving, _arrived) = channel();
        let mut s = Sequencer::new(arriving);
        let a = s.open(1, 100) as u8;
        let b = s.open(2, 200) as u8;
        let from = port(&mut s, a, READ_CAP | SUBS_READ);
        let to = port(&mut s, b, WRITE_CAP | SUBS_WRITE);
        let mut subscription = [0u8; 80];
        subscription[..4].copy_from_slice(&[a, from, b, to]);
        assert_eq!(s.ioctl(a, 0x30, &mut subscription), 0);
        assert_eq!(s.ioctl(a, 0x30, &mut subscription), -EBUSY);

        let mut queue = [0u8; 140];
        assert_eq!(s.ioctl(a, 0x32, &mut queue), 0);
        let mut start = Event::new(events::START);
        start.set_dest((SYSTEM, 0));
        let mut note = Event::new(events::NOTE);
        note.set_source((a, from));
        note.set_dest((SUBSCRIBERS, 0));
        note.head[16..20].copy_from_slice(&[0, 60, 100, 0]);
        note.head[20..24].copy_from_slice(&1u32.to_le_bytes());
        // Tick 2 of 96 a quarter at 120 a minute: about 10 ms.
        note.set_time(queue[0], false, 2);
        let bytes = [start.encoded(), note.encoded()].concat();
        assert_eq!(s.write(a, &bytes), bytes.len() as i64);
        let mut read = Vec::new();
        assert_eq!(s.read(b, 1024, &mut read), -EAGAIN);
        std::thread::sleep(Duration::from_millis(30));
        s.due();
        assert_eq!(s.read(b, 1024, &mut read), 2 * events::SIZE as i64);
        assert_eq!(
            (read[0], read[events::SIZE]),
            (events::NOTEON, events::NOTEOFF)
        );

        let ask =
            |s: &mut Sequencer, owner, op| s.request(owner, &[op, 0, 0, 0, 0], &mut Vec::new());
        assert_eq!(ask(&mut s, 1, CLAIM), 0);
        assert_eq!(ask(&mut s, 2, CLAIM), -EBUSY);
        s.gone(1);
        assert_eq!(ask(&mut s, 2, CLAIM), 0);
        assert!(s.subscriptions.is_empty() && !s.clients.contains_key(&a));
        assert!(s.queues.is_empty());
    }
}
